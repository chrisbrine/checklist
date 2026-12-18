# Move and recovery

Phase 7 implements a repeatable move on an owned consistent copy. Phase 10 admits
production writes once the operator and owner accept its evidence. The Swift source
remains authoritative before that point. No dual-write. Preserve a signed known-good
bundle, the original database generation and exact managed files for rollback.

## Export format and inputs

Use a verified, filesystem-inclusive capture of the stopped Swift store. Before
capture, stop the legacy service and prevent its launch agents, shims and maintenance
processes from reopening it. The store must be checkpointed and have no SQLite
WAL, shared-memory or rollback-journal sidecars. A rehearsal uses an owned copy of
the newest protected backup. Rehearse the
full startup/pre-upgrade backup path with the exact staged source and actual retained
families on the owned copy. Read backup SQLite in immutable mode and use the required
`checklist_storage_v2` collation. The exporter pins a verified root descriptor and traverses every component using
descriptor-relative no-follow/type checks. Verify and copy the same open descriptor.
Reject swapped/symlinked ancestors, unexpected file types, and paths outside the
verified root. Finish or record uncertain native effects before stopping the
service, and keep the original store unchanged throughout the move.

### Media deletion capture gate

Under the source writer fence, check the same snapshot that will be exported.
Refuse capture while a media-round deletion graph or its history rewrite is
unfinished. Check `media-round-deletion-graph:` and
`media-round-deletion-history:` progress, graph membership and handoff
journals, receipts still in `deleting`, and descriptor
and kept-attachment pages. Verify each retained active page belongs to the
settled scoped parent and active page generation. In particular, a staged
descriptor page can precede its parent. Refuse any unexplained parentless page,
including when no corresponding progress marker can be validated. A page already
proved retired by the source's own rules keeps that retirement disposition.
Report the scoped parent/round or page ID and the failing condition on the
operator channel. Do not export unfinished rows, invent a parent, or run
recovery from the exporter. Resume only after authorized source reconciliation
and a new fenced capture. This keeps partial graph work in the system that
owns its progress and byte protection.

### Manifest and records

The move format is private and versioned. Use a manifest JSON document plus ordered
NDJSON streams by SQLite table, `records.type` and recognized metadata namespace or
command disposition. Manifest key set is `format,version,source_fingerprint,schema_version,
captured_at,source_snapshot_id,source_fence_id,event_head,sqlite_event_high_water,files,families,managed_inventory,exporter_build,source_incarnation`.
Take `source_incarnation` from the verified captured store's identity. Compute the
source snapshot ID over the canonical source scope, source incarnation, fence ID and
verified file/family inventories, excluding the snapshot ID field itself. Each file
descriptor contains relative traversal-free path, byte count, SHA-256 and record count.
In version 2, `files` and `managed_inventory` each hold a descriptor for a
compact JSON stream, respectively `inventory/files.ndjson` and
`inventory/managed.ndjson`. Both descriptors are part of the snapshot seal.
File descriptors are ordered by their exact paths. Managed inventory lines
carry the captured authority, unavailable, and external entries, ordered by the
UTF-8 bytes of the compact JSON identity tuple (family, source ref,
representation, project, ticket, pending-deletion source locator). Each
identity occurs once. The pending-deletion locator is null for other entries.
Admission checks each stream's path, SHA-256, byte length and row count,
including LF delimiters. It reads at most one line at a time, with the same
16 MiB line cap as record streams. The file catalog has at most 500,256
descriptors, covering the source's 500,000 materialized paths and the fixed
stream registry. The family list remains inline and uses only registered
table/label pairs. The manifest limit remains 128 MiB. Readers also accept
version 1 with inline file and managed inventories.
The importer copies the managed stream to an anonymous local file and validates
the sealed copy before using any managed rows for writes. Keep the bundle's private
staging parent writable with space for one copy per concurrent importer. This
local space is separate from the PostgreSQL and Garage staging budget.
Each family has table/type label, counts by disposition and hash of the ordered logical
records. Each NDJSON line has
`{key,revision,disposition,source_ordinal,source_epic_payload,body}` in compact JSON
with keys ordered by UTF-16 code units and an LF terminator. Every retained number
inside an original SQLite JSON document keeps its source token, including its
decimal digits, exponent spelling and signed zero. Typed SQLite integer envelope
fields that exceed the interoperable range use decimal strings. Manifests and
signing inputs keep their RFC 8785 serialization. For each
order-bearing family in the [mapping](data-mapping.md#sqlite-tables),
`source_ordinal` is the exact signed decimal `records.rowid` from the same fenced
snapshot. Include it in the family hash and validate uniqueness across those rows.
Every command disposition carries its exact signed decimal `commands.rowid`
([command exporter](../../server/crates/checklist-cli-move/src/move_tool/export/streams.rs#L322-L369),
[import validation](../../server/crates/checklist-store-records/src/importer/bundle.rs#L225-L238)).
For other lines it is null. For source records and events, attest
`source_epic_payload` as `valid`, `invalid_payload` or `payload_too_large` on the
original logical JSON before canonicalization, redaction or splitting. Use the
2,000,000-byte source limit. Mark any retained source that cannot support proof;
an unsupported record still stops import under the normal disposition rules.
Import walks each record's complete body and indexes every Epic it names. A
`storage_job` or `cleanup_job` record lands in `storage_jobs`, which the
structural index leaves out, so `payload_too_large` records no unproven row for
it: no index writer could clear one, and the retention proof matches current
storage-job documents directly. Its `invalid_payload` still does. Migration
`070233` (CL-706) retires the rows earlier imports wrote for such jobs after it
proves that neither the job's current header, items and pages nor its detached
`legacy_payload_id` body names an Epic, an Epic history event or a retired Epic
target.
Other lines use null. Key tuples remain in byte-exact lexicographic order.
Order events by numeric `seq`. An invalid value
or unknown family stops export with a type and scoped ID in operator-only diagnostics.
Export scoped business history to approved encrypted staging. Apply the versioned
[result and event allowlists](api.md#durable-result-and-event-fields) recursively to
journal rows, events, payload parts and nested imported envelopes. Strip reusable
authority, byte-bearing read results and local file capabilities. The portable
format contains safe references and data only. An owner download uses the typed
`portable_export` manifest and exact parts in `checklist-exports/portable/`.
Full operator recovery images, object copies and manifests use binary `age`
encryption on the private backup filesystem.
On Nalgrove it defaults to `/mnt/pool/backups/checklist` on the HDD pool. Only
the recovery worker can read the root and its X25519 identity file. Recovery
decrypts the selected dump and matching object bytes into private staging while
checking their recorded sizes and digests. The protected root receives ciphertext
throughout staging and publication. For manual recovery an operator can
stream an artifact through `age -d -i <identity-file>` into private staging and
check it against the same manifest before importing it.
An operator-produced portable projection must pass the same allowlist before
publication. See [backup and migration](objects.md#backup-and-migration).
They may contain historical cryptographic verifier state, never plaintext live
capabilities or exportable owner keys. Fence restored authority before serving any
request. The unchanged Swift backup records source exclusions.

Each managed descriptor carries source family/ref/representation, owner project and
possible ticket, size, SHA-256, source inventory state and scoped locator. Verify regular file type and digest from the same pinned descriptor used for
the bounded copy. Read authorized captured symlink text from its verified parent
descriptor without following the link. Already-cleaned or historically
settled missing items have no synthetic byte data. A required unexplained missing file
blocks the move. Keep old unrelated backups, scratch, caches and drafts at their existing
sources. Record counts and reasons for exclusions. Store no secret in a move bundle.

## Stage and verify

1. Initialize PostgreSQL and S3 as an isolated destination with admission `importing`.
   Pin exact source snapshot, server build, schema and import manifest digest.
   Pre-create UTC event partitions. Import stable IDs and revisions via bounded
   `COPY` into staged tables, then resolve FK edges and build derived indexes. Validate
   taxonomy, project policy, aliases, Triage membership/returns/orchestration, owner
   provenance, request and review lineage, and generations against source counts.
   Read all required source ordinals before building indexes. Start live order
   allocation above the greatest imported ordinal and retain the verified
   enrollment order for eligible inbox projects.
2. Stage and independently verify new object keys, versions, sizes and digests.
   Journal each imported family and object by stable source digest and locator.
   Use the same immutable file and object semantics described in [objects](objects.md).
   No object inferred from a filesystem or bucket listing becomes a live reference.
3. The verifier independently rereads target projections and generates counts and
   SHA-256 per family, schema-declared field set and each ordered parent/ref
   expansion, including Overview requests, facets and inbox project/delivery order.
   Reconstruct the expected target canonical records from the exported source
   transform and compare those with independent target serialization. Hash original
   bytes before and after upload. Match every source row to retained, split, redacted,
   tombstoned or excluded; report no unexplained difference. Verify command replay,
   event floor/head, query parity, object manifest and sampled content reads. Read the
   SQLite allocated high-water from its consistent snapshot, validate it as an
   internal nonnegative integer and initialize the target head to the greater of
   retained maximum and allocated high-water. Preserve original event identities
   and confirm allocation beyond a deleted tail. Hash the
   object key/ownership graph and exact per-file SHA-256 for all required managed files.
4. Disabled historical authority is part of the expected transform. Rotate epochs,
   token/cursor keys and owner devices. Preserve former claim/attempt and Triage
   snapshots and unacknowledged delivery states. Fence old live claims from writes.
   Keep original file scopes of ended and fenced attempts as ordered typed history,
   including paths with no available workspace. Never synthesize a physical bind
   from source history. A verified re-enrollment of the exact native identity can rebind its eligible
   claim only with an ordinary current recovery check, fresh verified storage
   identity/alias proof for the file scopes and fresh claim fence.
   An ineligible/unknown holder needs the existing reasoned recovery/takeover.
   Quarantine old outbox entries and preserve distinct outcomes: never dispatched,
   definitively refused, delivered, acknowledged and unknown. Keep exact attempt,
   provider effect ID and dedup reference where proved. A lost provider response or
   original dispatch admission with no terminal proof is unknown. Permit pickup and
   reconciliation by an eligible session. Re-admit external dispatch only with
   definitive no-effect evidence or verified provider idempotency for the same
   semantic effect identity. Rebound authority and a new delivery ID alone never
   admit dispatch. Apply this rule to new worker lease loss as well. Imported owner
   answers retain historical provenance without new proof or grant. Keep backup
   retention inactive until fresh signed rule consent in this incarnation. Refuse
   a legacy answer as `answer_from_other_installation` even after destination rebind.
   Keep the legacy rule, answer, confirmation, settings pin manifest digests and
   upgrade protection receipts as history. Source backup paths supply no authority.
   Import stable legacy command namespaces and reserve each original accepted UUID
   before promotion. With signed owner and snapshot-continuity evidence, bind the
   historical owner aliases proven to be this installation owner to the stable
   owner principal. For a worker require the trusted host's exact provider/session
   lineage, original installation and scope plus current grant; preserve the
   canonical historical session with a newer authorization generation. Record the
   binding under unique source-snapshot/principal identity. Reject conflicting
   bindings; ambiguous or unproved namespaces stay fenced. Matching verifies the
   original Swift digest. Unsupported digest gets authorized status-only access.
   Escalate conflicting alias results to reconciliation without execution. Replay of
   allowed owner or worker receipts confers no old authority or secret.
   Reconcile stale failed backup metadata before the authority transform. Require
   the operation and its exact committed receipt to match the incarnation verified
   from the captured store and sealed by the manifest. Matching foreign rows
   do not qualify. Keep the original result, operation ID and retirement/expiry,
   or keep the first terminal error absent proof. Map a safe inline interruption
   to the typed current code and its deadline. Preserve the original terminal
   time, outcome, method-specific envelope and any earlier retirement. Do not
   create a private slot for it. Import any real old private link, including a
   retired one, and its original removal scope even after a successful retry.
   A legacy attachment read may retain its historical success after its reply
   expired under the [attachment read tombstone rule](data-mapping.md#historical-attachment-read-status).
   The current error lifetime remains independent. Imported operations never
   dispatch or readmit under old authority.
5. Reconstruct the closed-retention schedule with explicit due dates, requiring fresh
   proof before removing bytes. Carry preserved user-visible receipts and wake reasons.
   Keep scoped media-round deletion receipts and page generations bound to the
   round or its tombstone. If the Swift round row is physically absent, require
   the published receipt with exact project, `cause=media_round_delete`, matching
   round and deletion audit IDs, and its committed command lineage. The graph
   must be settled. Kept-attachment audit pages use the cumulative item count as
   their decimal offset. Replay returns the original ordered audit. Verified
   pending byte cleanup retains its own state. Match the
   receipt's stored parent principal, command ID and intent digest to the
   captured command journal. Verify the graph first-reply marker names the
   same receipt, project and round, or verify the inline first reply against
   the receipt. For an already retired command body, preserve its retirement
   and require the exact retained digest and corroborating scoped deletion
   commit evidence. Missing or contradictory evidence blocks the move.
   In one target transaction insert a single `media_records` row with the
   original round ID, exact project, `family=media_round`, `state=tombstone`,
   revision 1 and empty details, then insert the stable receipt and its
   active descriptor pages. This is a target sentinel revision with no source
   round revision. Reserve the ID and mark the derived row in the verification
   counts and hashes. It has no live media fields, read projection or new live
   references. Verify the original ordered first reply and declared descriptor
   count. Preserve receipt lookup, authorized replay and receipt retirement.
   Preserve the consumed legacy copy-retry flag. Retain the old
   backup row-order watermark as history and leave the target proof watermark
   unset until it observes a newly verified target generation.
   Confirm unexplained/missing proofs are held and stalled jobs can reconcile. Switch
   the target to `read_only` for projection checks. Produce a signed verification
   receipt referencing immutable source and destination hashes and every discrepancy.

A failed attempt discards its isolated destination and attempt directory.

## Rehearsal, cutover and rollback

### Cutover threat model

The move process is the only writer from preflight through durable promotion.
Before capture, the legacy Mac service is stopped and its launch agent is
disabled. Before import, every destination PostgreSQL role except the mover
has `NOLOGIN` or lacks `CONNECT`, and no other client is connected. The
Checklist service container stays stopped until promotion ends. The Garage
bucket is new for each attempt and only the mover key can write to it. The
driver checks these conditions at the start of the run and refuses a mismatch.
The mover must be able to set `synchronous_commit=on`, and PostgreSQL must
have `fsync` and `full_page_writes` enabled. The mover and verifier must be
able to clear inherited PostgreSQL session deadlines. Garage must use the
checked single-node deployment with synchronous block and metadata settings
and a confirmed flush on both backing filesystems before promotion.
The owner hook confirms the verified graph over HTTPS inside the locked run.
The signing endpoint has no access to the mover's filesystem, credentials or
private service network. The driver sends the proof to sign. An operator or root
user who edits the source or destination during the run is outside this model.

Record graph, object bytes, schema and grants must match exactly. The bucket
must contain only journaled objects and no unfinished uploads. The source
must stay unchanged from capture through promotion. Completion requires a
durable cutover marker. A failed gate discards the attempt. Timing is reported
and is never a completion gate.

#### Environment

The owner moves the preserved Mac store from APFS into the Nalgrove deployment
described by `deploy/nalgrove/`, with its rendered Garage paths and PostgreSQL roles.
Use an owner-private workspace below `~/Library/Application Support/Checklist Move`
on macOS or `/srv/appdata/checklist/move` on the Nalgrove ext4 host. Local synthetic
rehearsals on Nalgrove also use ext4 for the source. Admission allows these native
filesystem types only. The owner's storage below the filesystems, including disks,
RAID and controller caches, is trusted and outside the move's threat model.

### Forward run

One invocation holds an exclusive workspace lock from source preflight through
completion or cleanup. Before creating workspace files, it compares directory
identities throughout both trees and along both sets of ancestors. It refuses
overlaps, shared file inodes, repeated directory identities and mounts inside either
tree. It establishes the
quiescent source baseline before the first fresh write. It projects the retained
source read-only and refuses values the destination cannot represent exactly.
The private refusal gives a total and at most 1,000 entries with record kind,
stable ID, field path, reason and measured size. The owner corrects the listed
source records in the legacy app. Rehearse from the newest protected backup to
run the same check before cutover. This refusal creates no destination or
attempt directory. The capture comparison still checks the original SQLite
bytes. The independent verifier checks representability in its source projection.
It captures the quiescent source and exports to a new attempt directory.
Before provisioning PostgreSQL and Garage or discarding another attempt, it
checks the actual sealed frames, manifest size, and captured managed keys,
sizes and scopes. The pinned importer runs `move-import preflight` against the
sealed manifest. It runs the projection's source conversions and encodes the
SQL arguments in memory, with no connection to PostgreSQL or Garage. The
receipt binds the manifest and importer build. It gives the total rejected
rows and the first 1,000 private stream positions and reasons. The independent
verifier derives the source projection from SQLite, compares it with the
sealed export and completes its expected graph before provisioning. The initial
SQLite scan checks the source grammar, scalar constraints and sealed input
bounds. The independent projection checks the rendered PostgreSQL size once
for each final evidence frame, including cleanup heads, expanded child rows,
inline and split replay, and application joins. Any refusal at this step removes
the new attempt directory.
The source and export checks use the
[move limit table](../../server/crates/checklist-move-json/src/limits.txt).
The caps include 16,777,216 bytes per sealed line with its LF, 33,562,624 bytes
per PostgreSQL evidence line with fixed-point numbers, 512 UTF-8 bytes per
mapped entity ID, and 2,688 encoded bytes per staged identity. The
[data mapping](data-mapping.md#postgresql-text-and-json-input) lists the
payload, manifest and object bounds and how the preflight charges them.
The driver verifies the fresh destination, imports the bundle and independently
verifies the stored graph. PostgreSQL enforces its schema and transaction
constraints during import. A cutover then obtains the exact
owner approval, compares the current SQL graph digest under the same lock,
reads the replay rows in the same snapshot, promotes the destination, and
checks promotion's changes. Import and promotion force synchronous local WAL
flush at commit. The mover and verifier clear statement, transaction, idle
transaction and idle session deadlines at connection start. The mover keeps a
bounded lock wait only on admission. The verifier disables libpq client TCP
keepalives and keeps a ten-second connect timeout. Both clients pin PostgreSQL
text rendering and parsing settings. The grant digest includes the database ACL, relevant role
attributes, membership options, and the roles each relevant role can inherit or
assume. The verifier checks grants and performs a
ticket read as the disabled service role at the end of the same promotion
readback snapshot. Completion requires `cutover.json` and a matching
`cutover.fsync.json` digest record written after the marker's directory sync.
On macOS the driver uses `F_FULLFSYNC` for these file and directory flushes.
A cutover retry checks the completed database identity and re-reads the
journaled Garage inventory, namespace and object bytes before reporting
completion. If that check fails, the driver retains the completed records and
destination for investigation. A rehearsal discards its disposable destination
after verification.

Garage preflight checks the rendered Compose service, mounted configuration
and writable binds. With the Checklist service stopped, the mover recreates
only Garage and waits for its health check. It requires a new container ID and
process generation and verifies the same configuration and directory identities.
It checks the provisioned bucket and one live storage node on that generation.
The Nalgrove move accepts
Garage 2.6.0 with replication factor 1, consistent mode, SQLite metadata and
both `metadata_fsync` and `data_fsync` enabled. The block writer can reuse an
existing file, and Garage's SQLite WAL `NORMAL` mode can acknowledge metadata
before a power-safe commit. The move checks that both configured directories
use writable ext4 with barriers. It checks the open SQLite database and WAL
against that configuration and walks the storage trees once to refuse links.
It holds the original filesystem descriptors through the final sync after object
readback, when it rechecks the live deployment, mounted configuration, directory
identities and SQLite handles. The writer probe, object readback and final
flush all require the recreated container and process. The process identity
uses its PID, Linux start generation and an open pidfd.

Each failed or interrupted attempt discards the whole destination, including
its database, namespace and unfinished uploads, and deletes its private attempt
directory. If the process cannot execute cleanup, the next invocation discards
both before starting any work. Each new attempt runs from capture. The cleanup
operation uses the attempt identity and never targets an active installation.
A retry syncs the attempt directory before reading either completion record.
Discard unlinks the witness if present and syncs its directory before dropping
the destination. It removes local attempt files after the drop is confirmed.

Log the elapsed run and offline intervals when available, with best-effort
phase timers and import work counters. The durable record contains observations
available before its write. Retry uses the marker and sync record. First
production service and authorized agent reconnect are observed separately.

### Schema and derived reads

The verifier inventories relations and routines from the destination catalogs.
It follows every relation attached to a Checklist relation across schemas. It
compares the definition, exposed columns and options of every view, and the
definition of every function and aggregate, against a reference generated by
replaying the reviewed destination migrations. The audit includes table and
column definitions, triggers and enabled modes, constraints, indexes and their
validity, defaults, sequence configuration, row policies, domains, collations
and rewrite rules. Monthly event partitions must have their exact UTC bounds
and match the checked partition template. Each monthly child must have the
parent's owner and the table ACL PostgreSQL assigns at creation. The audit pins
that owner's global and Checklist-schema table defaults and checks every month
against them. It also checks that monthly columns have no explicit grants.
The mover uses the parent owner's role for partition creation and restores its
prior role for the remaining import.
Unsupported catalog kinds fail closed.
A new view needs an independent
result rule. Compare the exact rows, including duplicates, of
`operation_semantic_commits`, `cleanup_backup_generations` and
`media_deletion_journal_members` from their underlying checked records.
The same check covers derived terminal-media and Agents rows. Application
projection checks and literal reference checks remain separate read comparisons.
The literal proof compares every stored edge and unproved source, including
keys and values that identify attachments, objects, object keys, events, Epics
and media. The [generated SQL reader inventory](../../server/crates/checklist-difftest/fixtures/7Ac/schema_readers.json)
lists the store consumers of each derived read model.
The signed target graph includes the verified schema definition inventory hash
and the deployment's pinned schema, relation, column, routine and domain grants.
See [value comparison](data-mapping.md#value-comparison).

### Source and promotion boundaries

Establish a preserved-file baseline from the quiescent store before capture.
The baseline covers the database, managed bytes, link text, directory entries
and file modes under the preserved root. Hash the database after the tree walk
and after the last SQLite connection is closed. Recheck the baseline and sealed
capture before publishing verification and exposing the promoted destination.
Bind the marker to the manifest generated in this attempt. Compare all selected
SQLite schema and table values, including row IDs, to the preserved store. The
capture uses a rollback-mode header and the preserved checkpointed database may
retain its WAL-mode header. Both files are opened immutable and in query-only mode.

Verify the pristine graph before owner enrollment. Owner approval signs the
exact verifier receipt for this attempt, including its manifest and final graph.
The legacy signed `expires_at` field remains part of the receipt format and is
observational. Promotion enrolls the pinned owner device, signing key and
recovery key in the promotion transaction. The verifier checks these exact
authority rows after the transaction. Worker re-enrollment and legacy principal
links use their normal authority proof after cutover. Compare the
same scoped authorities, the exact approved-evidence hash and admission mode.
Derive the exact command and interruption replay deadlines from the committed
promotion timestamp. Check both write flags before exposing the target.
All other values in those relations stay exact. SQL schema and derived-reference
checks remain part of graph verification.

Promotion takes the installation lock and verifies the signed receipt, source
marker and current owner approval against the fresh fenced destination. Until
the invocation succeeds, keep production routes and workers disconnected.
Once the destination is exposed, each semantic write marks
`semantic_write_seen` in its committing transaction. Each external dispatch
commits `external_effect_admitted` before the provider or object effect. A lost
response still crosses the boundary.

### Scoped owner grant after promotion

For a retained move that enrolled the owner without the approved project's
grant, the release operator can apply one scope after promotion. Keep ingress
closed through the grant and verify closed startup, the exact writable
installation, and a clear cutoff first. The original importer, verifier, and
signed owner approval stay in use for the move.

Use the separately reviewed pre-promotion release decision to produce the final
grant plan and its exact SHA-256. Mount the plan read-only at
`/run/checklist-cutover-owner-grant.json` from a root-owned file. Run the pinned
runtime helper with the established runtime database configuration:

```text
checklist-server --post-promotion-owner-grant /run/checklist-cutover-owner-grant.json PLAN_SHA256
```

The plan names the exact installation, original approved promotion evidence,
owner principal, device, generation, signing-key fingerprint, and one project.
The helper refuses a replaced, revoked, or differently scoped grant. The first
insert and `semantic_write_seen` commit together with synchronous durability.
From that commit the operator must recover forward. A retry of the same plan
only acknowledges the exact active grant. Complete the owner read and signed
backup before opening object ingress.

### Additional owner project grants after the semantic cutoff

On a running promoted installation, the release operator can grant the current
owner device access to explicitly approved existing projects. Mount a root-owned
plan read-only at `/run/checklist-owner-project-grants.json` and use the runtime
database configuration. The one-shot starts no listener and applies no migrations.

```text
checklist-server --owner-project-grants /run/checklist-owner-project-grants.json PLAN_SHA256
```

The plan contains `server_id`, `incarnation`, `owner_principal`, `owner_device`,
`owner_generation`, `owner_key_fingerprint`, and a nonempty `projects` array.
Each entry contains an exact `project_id`. An explicitly approved restoration
also supplies the current `revoked_generation`. A plan for a missing grant
cannot undo a revocation. Restoring a revoked grant advances its generation.

Each project commits independently with synchronous durability after the helper
locks and verifies the installation, owner scope, and project. Unknown and
archived projects are refused. Each successful commit emits one JSON line with
`project_id` and an `outcome` of `granted` or `already_granted`. If a project
cannot be confirmed, the helper reports it and exits nonzero after trying the
remaining entries. Read back the grants for the exact device before relying on
the result. An active grant keeps its generation when retried.

### First signed backup after promotion

Before the signed backup, read back the event partition maintenance function
owner and the dump role's access to each attached partition, including
partitions created after the initial runtime grant restore. Use the documented
[Nalgrove role matrix](../../deploy/nalgrove/README.md#initialize-or-migrate-the-intended-target)
to reconcile only the affected authority.

The signed app normally recovers the first cutover backup intent. After the
cause of a terminal rejection is fixed, verify that its operation has no
pending work or retained effects. Then `--capture-cutover-backup PROJECT --retry-rejected OPERATION_ID`
can retire that rejected local feature and sign one new request. An absent,
pending, uncertain, or successful result does not authorize a new request.

### Rollback cutoff

Before the first write or admitted external effect on the new server, fence and
discard that target and start the legacy service again on the unchanged store.
After the first write or admitted external effect there is no rollback. If the
boundary is uncertain, keep the legacy service stopped and recover forward.

## Private importer hand-in

The importer takes a private bundle directory and an independently approved
SHA-256 of its exact `manifest.json`. Supply the original Swift capture manifest
with `--capture-manifest`, the durable marker with `--source-fence`, and the same
approved marker SHA-256 used for export with `--source-fence-sha256`. The importer
reconstructs the 7Aa source fingerprint from the original manifest. The marker
must name that capture manifest and match its bundle fence, incarnation and time.
A destination is a freshly initialized
PostgreSQL installation in `importing` mode and an isolated Garage namespace.
The journal pins both manifest digests, the exact marker digest, the source and
destination incarnations, target build and Garage endpoint and bucket. The importer
also writes a unique namespace token under the private import prefix and verifies
its bytes during independent verification and promotion.
For projection v6, export again from the sealed capture and run the projection
in a fresh disposable PostgreSQL installation and isolated Garage namespace.
SQLite allocates record row IDs and command row IDs independently. The staged
record-order column contains only record orders. The importer validates command
orders in their own namespace from the sealed frames and derives replay
retention from those original row IDs. The verifier checks both routes. An
older partial target with command orders in the record-order column needs an
empty disposable target.

The importer and verifier compute the v6 digest independently.
Within a family, binary COPY sends bounded buffers in one transaction. The digest,
ordered identities, counts and final event head must agree before that family
commits.

Set `staging_budget_bytes` in the private operator profile. Provision isolated
PostgreSQL and Garage volumes with independent capacity limits and leave headroom
for PostgreSQL WAL, indexes, temporary files, and Garage's storage overhead. The
importer checks the combined estimated first-pass cost and persists a charge before
each COPY, projection and namespace upload attempt, before the first copy of each
managed object, and before each retry of a multipart copy with a recorded upload ID.
The account includes raw and projected rows, indexing and spill allowances, staging
objects and each final scoped copy. Retries keep their earlier charges even when a
failed write left no visible object or row. A charge that would reach the limit is
refused before the write starts.
Managed objects copy in batches of 512 with at most 16 copies at a time. After the
first failed copy no new copy of the batch starts. Each started copy finishes before
the error returns, so a failure in one copy cuts off no copy that has started.
The importer logs each failed copy with its object key.
A resumed object is charged again only when its journal entry holds a multipart
upload ID, because parts of that upload were written. The batch charge commits
before the importer aborts that upload and clears its ID. A refused charge, or a
stop between the two steps, keeps the ID, so the next resume charges the object
again. A resumed entry without an upload ID belongs to a copy that wrote no part,
or to a small object, which is one PUT. The first charge covers that retry, as it
covers request retries within one run. A failed small PUT can leave unreferenced
Garage blocks until Garage collects them; the headroom for Garage's storage overhead
covers them. Charges are never given back. A `StagingBudget` refusal is final for
that target: the operator provisions a new disposable target with a larger budget.

Managed bytes stage under `system/imports/<incarnation>/<manifest-sha256>/<sha256>`.
The importer opens the source read-only under a pinned directory. It reads back
a staged S3 object to verify its length and digest before recording progress.
Unexpected bytes at a reserved key refuse the attempt. Multipart uploads use
parts of at most 8 MiB. The importer records the upload ID before sending parts.
The importer finishes final object transfer and verification before taking the
projection transaction. Projected references derive from verified source scope
and inventory and require a matching final object journal entry.

Application projections and the promotion boundary commit in one transaction.
Unknown or unrepresentable business data leaves the destination importing.
The importer records a separate projection digest for the independent verifier.
The v7 digest binds the destination, manifest, source snapshot, SQLite high-water
mark and sorted part list. It encodes each part's row count and byte length as
decimal strings.
Event partition retirement approvals start empty and must be issued for the new
installation.
The independent verifier signs the target graph digest, the exact source fence
digest and all capture and destination identities. Two different public keys
must validate that receipt and its exact owner approval. During promotion the
importer holds a shared lock on the source fence marker and verifies the current
pinned destination owner signing key. The private operator profile names the
owner device, principal, and public signing and recovery key files. The Mac's prepared
Secure Enclave key signs the exact approval with interaction disabled. The forward driver
supplies both signed files from its private attempt directory. Promotion registers the
pinned owner device at generation 1. The app then uses the same key on the owner
reauthentication routes and stores the issued refresh credential for silent reconnect.
The importer reads the source marker without write access.

The private recovery worker may pass independently verified restored PostgreSQL
and managed bytes to the application recovery boundary after isolating and
durably fencing the database. Recovery records the backup and verification
digests, rotates the incarnation and epochs, and fences the restored credentials,
sessions, claims and leases in one transaction. Fresh external key files, enrollment
and an approved reopening are separate operations.
