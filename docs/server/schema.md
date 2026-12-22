# PostgreSQL storage contract

[Schema SQL](schema.sql) is the phase-2 baseline in the `checklist` schema. Apply it in an
empty database inside one transaction. SQLx owns forward migrations. Copy the initial DDL
into its first migration, then keep the applied SQL immutable. Use a migration role for DDL,
an app role for scoped DML and a separate backup role. Set a fixed search path for each
connection. The app role cannot create schema, modify the migration ledger or replace
owner-proof validation.

## Rows and constraints

Keep one bounded audit event per changed ticket and the operation's summary event.
The allocator reserves an ordered range once per transaction and inserts it in
bounded pages. That lets an exact compound status remap cross the old 199-ticket
limit. An audit event carries the stable IDs, revision and small typed change.
The protected command journal owns detailed results that exceed an event row.

For a reviewer report submitted as exact inline bytes, an authorized review
claim binds the original command to one 4A upload. The copy fence recognizes the
reviewer role for `review_evidence_add`. Both publication and review attachment
recheck the original authority. Command rows retain the upload identity and
digest. Report bytes stay in object storage and the upload capability is transient.

- `project_id` is always part of a project lookup or update. IDs are byte-exact in
  the database. The repository honors prior UUID normalization when resolving an ID and
  rejects ambiguous aliases. Display keys are project scoped. The source importer validates
  ID width before loading. IDs wider than 512 UTF-8 bytes need a reviewed family-specific
  mapping before promotion, with the original representation retained. Indexed names
  and keys use their existing validated lengths.
- Status, archived, trashed, readiness, actual claim, planned assignment, review outcome
  and advisory work health are independent fields. The Active filter uses status category.
  Require one live Epic on every ordinary ticket. Use the historical ticket tombstone for
  a purge; validators for incoming relations treat it as unsatisfied. Primary Epic changes
  require an atomic reconciliation. Triage membership has a single open interval per
  ticket; orchestration allows at most one current row for a Triage and per session/project.
  It stays open through uncertain native state. Keep membership exits and frozen batches.
- Attempts and review targets have typed IDs and revision heads. The ticket's live attempt and manifest must belong to that ticket.
  Composite foreign keys also bind parent attempts and manifest authorship attempts to
  the same ticket, review attempts and verdicts to the exact request/manifest/gate, and
  supersession to the same ticket and gate. Hold the ticket row while replacing the
  active attempt. A unique partial index is a second guard. Check that the pointed
  attempt is live and top-level, the parent chain is acyclic, and the live manifest,
  contributor identity and current session generation are valid under that fence.
  Persist immutable source/assessor/author snapshots and exact review, finding and waiver
  evidence. Review return and completion effects occur under the same ticket revision.
- Delivery states, message/recipient IDs and generation are typed. Receipts can point to
  a departed or missing historical target. Preserve the raw IDs without inventing a new
  live record. Writes that add or acknowledge a live delivery check the current scoped
  relationship under lock. The outbox and lease state never determine acknowledgment.
- Project snapshots, forms, evidence, provider receipts and flexible document fields use
  family-validated JSONB. The workflow/media table's family and indexed columns are part
  of its schema. Each repository has a closed family/write allowlist and validates the
  structured fields before persistence. Historical unknown fields require reviewed mapping.
  Regular inline JSON is limited to 256 KiB including its PostgreSQL text representation.
  Larger allowed logical fields and accepted results use ordered 256 KiB payload parts
  with a length and SHA-256 envelope. Limit normal live documents to 8 MiB and
  any stored envelope to 16 MiB and 64 parts. Larger supported legacy documents or
  existing whole-list replies use ordered bounded pages and streaming. Never rebuild
  an unlimited document from the pages in memory. Apply the inherited lower limits.
  Before publishing any payload reference, verify in the same transaction the exact
  part count, ordinals from zero without gaps, total bytes and SHA-256 over that order.
  Recheck declared length/count before charging and decoding. Reject inconsistent
  aggregates without exposing any parts. Preserve stable item order and digest. S3 objects keep
  file bytes out of PostgreSQL; payload parts are JSON/receipt bytes. Storage jobs keep
  typed summary counters and ordered item, object and cache sections. Ordinary list
  queries never load the job's complete descriptor list. A fenced live removal pins
  its exact backup-object proof in `backup_object_pins` until reconciliation.
  Migration `070232` (CL-704) adds `parent_backup_id`, `storage_format`
  (`full_v1` | `incremental_v2`), `end_lsn`, `base_backup_name`, and
  `object_manifest_digest` to `backup_generations`, plus content-addressed
  `backup_sealed_objects` (`system/objects/<object_id>/<sha256>`, with
  `first_proof_order`, `removed_before_proof_order`, `retiring_by_backup_id`),
  delta-only `backup_generation_deltas` (`added` | `removed` | `relocated`),
  `object_sealed_backup_exists(...)`, and `clear_object_reason_v2(...)` so
  incremental backups never duplicate unchanged object rows and only hold removals
  for unsealed objects in `backup_capture_locators` until their batch seals.
- Bound indexed identifiers to source validators and enforce payload-specific field widths
  in the dispatcher. Use deferred foreign keys only for known transaction cycles.
  Do not synthesize parents to get imports through. Present out-of-scope or unresolved
  historical evidence as such. Missing required references block promotion unless the
  source contract recognizes their exact absent/settled state.

## Write order and recovery

Use `READ COMMITTED` for ordinary writes. Take installation/database and promotion
admission first. Discover advisory lock keys for all physically overlapping workspaces,
reservation storage identities, tickets, object versions and backup generations. Use
namespaced, length-prefixed byte-exact identities and ascending signed 64-bit order.
Aliases for the same physical scope share the same key. A hash collision serializes
two operations. Create the project work and removal fence rows with each project and seed them
during import. Acquire the relevant fence rows before reading authoritative
predicates. The common order is store removal and Epic-reference fences, project rows
below sorted byte-exact, then authorization, command and domain rows. The final event
allocator lock stays last. Hold only the relevant fences. Do no network I/O under SQL.

| Predicate | Shared fence and participants |
|---|---|
| Required prerequisite graph and availability | Lock the same `project_work_fences` row for claim, batch claim, pickup that grants authority, eligibility recovery, submit/completion, individual or bulk transitions including reopen, review verdicts that complete/return, relation add/change/remove, duplicate/supersede, archive/trash/restore/purge and status retirement/remaps. Take it before reading dependencies, target statuses and ticket liveness. Ready and Queue stay independent of required blockers. |
| Triage membership and orchestration | Use the same project row for atomic Triage transition, group add/move/remove, orchestration start/rebind/finish/takeover, claims and helper handling, handoff acceptance, submit/return, close/cancel and all bulk, retention or closure writers affecting those inputs. Under the fence reread canonical membership, revisions, applicable policy, return Triage and every member's transition predicate. |
| Exact active work/review | The shared project row and locked ticket/attempt/request/manifest rows cover claim/replacement, contributor evidence, verdict, review return and completion. Owner changes to ticket cleanup or work health take the project work fence before issuer, grant and journal locks. An exact committed settings replay skips the work fence. Validate the current exact target and all gates after gaining the fence. Preserve the source mismatch and no-partial-effect behavior. |
| Read holds, retention and backup | Use the capture/admission order and exact object/ticket fences in [objects](objects.md#backup-and-migration). |
| Permanent visibility removal | Use [removal fences](#removal-fences) for operation publications, ticket purge and media deletion before the relevant content or receipt rows. |
| Epic history and incoming references | Use the shared/exclusive row in [Epic deletion](#epic-deletion) before affected records or events. |

After the fences, lock current issuer and grant, insert or lock the command key, then
lock domain rows in table order (project, ticket, Triage, attempt, review, request,
message/delivery, object/receipt), then project and ID order. Reread every member and
cross-ticket predicate under the shared fence. Search for a material lock-set change
from optimistic discovery, including a move by the same agent. Restart the entire
transaction once if the set changed. A second race yields a retryable conflict.
Recheck expected revisions with targeted SQL predicates and row counts. Known blockers
use source codes and details (for example `TRIAGE_TRANSITION_BLOCKED` for atomic member
blockers). No member commits before the whole group validates.

Allocate the private insertion order for new ordered records after taking the
needed domain locks and before the final event allocator. Hold the transaction-level
`record_order_allocation` advisory fence through commit, in all writers that insert
ordered records, with no new domain locks or network I/O after taking it. Allocate
from the shared `record_storage_order` sequence so later commits cannot interleave
rows into an earlier ordered write. Updates keep the original ordinal. Import
supplies it explicitly before the target serves.

### Cross-project grant writes

`lock_container_project_grants()` serializes project creation, machine grant
replacement, container enrollment and folder changes, native first-project setup,
and all-project machine and browser pairing. After installation admission and
any removal fence, take this transaction advisory lock before existing project
work fences, then lock authority rows. Owner grant replacement locks the affected
work fences in project ID order, checks the machine binding, locks active broker
rows in session ID order, then changes the machine, workspace and session grants.
Container enrollment also takes the advisory lock before its work fences and
credential checks. Setup and folder binding take it before machine authentication.

Agent `project_create` discovers its home grant in a separate committed read.
During a fresh command, admission takes the advisory lock before checking the
session issuer and home grant and before token and project authorization.
Those checks hold issuer, broker, workspace and grant row shares through the
write, including its savepoint. `broker_project_access` reads the capability
intersection. The separate object route uses `object_authority` and locks the
broker before its project grant. Creations add new project rows and grants under
the advisory lock, including the bounded creator grant. Owner creation and
workspace revocation use the same early acquisition. Committed receipt replays
do not run grant-write preparation.

Machine and browser pairing verify the enrollment proof, then take the advisory
lock before the owner-state singleton used for fingerprint registration. They
register the new issuer and backfill grants. Browser pairing backfills archived
projects as well, so a concurrent restore receives a reader grant in either order.

### Physical reservations

The trusted machine host canonicalizes each 4,096-byte input under the enrolled root,
resolving an existing ancestor and composing a missing suffix. Preserve Swift's
volume-sensitive normalization and the declared path with the final link un-followed.
Store these as text. One verified physical execution volume or shared writable storage
namespace has one `reservation_storage` ID across all overlapping grants and projects.
Use common mount-relative coordinates for aliases of shared storage. Reject a writable
grant if alias identity or containment is unprovable. Lock the storage ID for every
read/check/write of active write reservations. Index complete canonical path hashes
and the hashes of component ancestors in `reservation_path_prefixes`, including
self and root. Probe candidate ancestors against exact hashes and descendants against
its own hash; verify exact byte equality or a component-boundary prefix in either
direction after the lookup. Bound expansion during indexing, and never truncate a
canonical path to an opaque ID. Check active rows before reporting conflict. Apply
Swift's exact frozen batch and ancestor/descendant exceptions. A foreign conflict exposes
no other project's ticket, key, batch or path.

The Linux container broker verifies that each existing path or ancestor has the same device and inode in the provider and host namespaces. Mount-root-relative coordinates make overlapping aliases contend for the same reservation. An absolute symlink inside the provider workspace resolves from that workspace's pinned root. The broker checks its normalized entries in both namespaces and prohibits mount crossings. A nested mount overlapping a requested path or subtree, a dangling alias, or an unresolved physical identity refuses the scope. Missing paths require a case-sensitive ancestor. The server creates the witnessed storage row inside reservation discovery, then applies the ordinary sorted storage and project locks.

The broker derives storage identity from the pinned workspace descriptor. Existing ext4 IDs retain `fleet-ext4-` and 16 lowercase hexadecimal digits. Other supported filesystems use `fleet-fs-` and a 64-digit lowercase SHA-256 digest. XFS geometry provides a stable volume UUID and identifies ASCII case-insensitive volumes, which the broker refuses. Btrfs uses the filesystem UUID from `BTRFS_IOC_FS_INFO` so parent and subvolume binds use the same namespace. The other drivers use the filesystem type and nonzero ID from `fstatfs`, falling back to `FS_IOC_GETFSUUID` for a zero ID. For missing names, ext4, F2FS and tmpfs must also prove the existing ancestor has no casefold flag. A generic clear flag cannot prove case-sensitive lookup on drivers such as NTFS3 with `nocase`.

A whole-volume migration that preserves the physical paths can retain its previous reservation namespace through the [container host mapping](dev-setup.md#workspace-storage-migrations). The host translates the proved identity consistently in the report and each file before signing. Existing reservations and frozen batch snapshots keep their original keys.

Imported file scope history uses `historical_file_scopes(project_id,attempt_id,ordinal)`.
It preserves the source canonical and declared paths and read/write permission even
when the old root has moved. It supplies no physical identity, path prefixes or live
reservation. Project it on the original attempt in ordinal order. Recovery of a
fenced unfinished attempt requires a fresh host attestation for the verified
physical storage namespace, current grant/root containment and alias checks. Then do
the normal conflict, lane, parent and generation checks before installing any live
reservation. Refuse when the identity is unresolved or the attempt already ended.

Lanes use `units` in 1–32. The same project fence covers lane capacity changes and
admission. Sum live reservations for the exact project, lane and parent, with NULL
representing top-level. Top-level capacity is policy or 1. Child capacity is the
exact parent's reserved units for that lane. Verify the stored lane parent is
`IS NOT DISTINCT FROM` the attempt's parent under the lock, including NULL. Retain
the source exclusions for ancestry and scope-adjustment checks. Preserve `LANE_FULL`,
`SCOPE_CONFLICT` and active-child refusals.

Keep authorization and command replay scoped to the current transaction. Exact replay
checks digest and current authority before it skips preconditions already consumed by a
successful command. Store the 30-day outcome and reference-protection summary with the
mutation. Save irreversible authorization intent before an external effect, revalidate
after long preparation and hold the relevant database fence during admission to the effect.
External effects use durable, independently reconciled intent identities and a generation fence.
Use 500 ms command lock timeout, 5 s statement bound on interactive work, and bounded
operation/preparation pages for longer work. Retry SQLSTATE 40001, 40P01 or 55P03 at most once
with jitter if there is no external effect in flight. A lost commit response reconciles
from the original command receipt.

Workers claim at most 16 eligible rows with `FOR UPDATE SKIP LOCKED` in a short
transaction, using the readiness or expired-lease index. An operation lane finds each
job's operation through the `operations` primary key (CL-696). Worker turns read only
unsettled rows (CL-691, migration 070225): `operations_active_idx` (queued or running, by
method and incarnation), `operations_unsettled_idx` (also recoverable and failed
`backup_create`: the semantic-commit repair's predicate) and `worker_jobs_open_idx` (jobs
not complete). A job reaches its operation by a uuid probe that keeps only the ID's exact
text. A lookup of one operation is its own statement, not an optional `$1 IS NULL OR`
filter. Increment lease epoch, owner and deadline before commit. Defaults are 30 s leases
and a renew before 15 s of elapsed work. Check `(id, lease_owner, lease_epoch)` on renew and finish. Retry transient failures
with 1, 5 and 30 s backoff only where no effect is possible or verified idempotency exists. Record the service error; an existing family with a stricter
matching-failure bound keeps that bound. Process paged durable operations as resumable
steps. A lost effect response goes to reconciliation using stable version/intent identity.
A revoked job cannot mint a delivery for another thread. Automatic cleanup and health
use due rows, bounded turns and backpressure. They confer no model authority.

### Removal fences

A preparation captures the relevant durable epoch before reading private content.
Take the project epoch for scoped operations and the store epoch for projectless and
store-wide restore, backup/pruning or import operations. An owner
`media_intake_preview` with selected local files takes the store epoch because
the file can originate in any project. Text-only and worker previews take their project
epoch. Permanent ticket or round removal increments the store and affected project
epochs with the deletion or visibility retirement. Receipt publication holds the
captured fence row and rechecks the epoch and prior retirement before writing any result
or error. An epoch mismatch retires the result in its original digest slot. A pending
selected-file preview aborts publication with `MEDIA_CONTEXT_CHANGED`. A removal can
publish its own content-free success, subject to exact receipt retirement. A round
deletion error can ignore only the visibility epoch advanced by that exact intent.
A pre-existing expired slot stays expired. Retire materialized payload links and
stale stream/page coverage in the same change.

Select existing ticket-purge receipts by exact structural references, including JSON
keys and string values for every removed ID. Also expire a matching-scope operation
error, import preview, or operation result over 4 MiB even without a named reference.
If those operation bindings are missing, ambiguous or historically owner-selected
without an explicit scope marker, use the store scope. If bounded inspection of any
other receipt cannot prove no reference, retry with a bounded streamed token check
or retire it conservatively. An unrelated project's known private receipt remains
readable when absence of a structural reference is proved. Round deletion retains
the source's bounded, exact structural history matching. Refuse if retained work or
recovery still requires a matched receipt. Preserve allowed content-free settled
outcome and redacted terminal-error fields for the corresponding operation. An
uninspectable matched row beyond the source's 16 MiB pass limit blocks round deletion.
Keep digests and IDs through scrubbing.

The first private error slot and original removal mode are immutable on the
operation. Use the indexed binding and original project, or store-wide selection
for selected-file previews, even after success. Retiring the slot clears its body
and payload and retains its digest tombstone and link. Import an unproved legacy
private scope as store-wide.

A failed operation needs a private slot, a typed current interruption, or both.
The typed interruption has `interruption_replay_until` and is the current error
even when it supersedes a private slot. Use its own terminal time plus 30 days
as the ordinary deadline. Preserve an earlier explicit retirement by shortening
that deadline under the removal fence. Once expired, the same projection stays
expired. Expiry or retirement of the superseded private slot does not decide
readability of the current interruption. Status, wait and exact replay use
`COMMAND_RESULT_EXPIRED` when the current projection expires, even if the slot
is still readable for private retirement work. Queueing and success clear the typed
code and deadline and hide the private slot. `OPERATION_RESTORED` and the two
first-terminal methods cannot readmit.

The startup `operation_semantic_commits` view takes the active installation
incarnation. Isolated move reconciliation passes the verified captured source
incarnation to `operation_semantic_commits_for` before rotating authority.
Both rows must match that enclosing incarnation and the exact scope, method,
principal, ID and both digest fields. Only a committed semantic receipt can
supersede stale failed backup metadata. The commit flag survives body
retirement and expiry. Reconciliation preserves the original operation ID.

### Storage receipts and backup consent

For a media-round deletion, `storage_jobs` refers to the scoped `media_round`
row through `media_round_id`. A receipt-only source creates the minimal typed
tombstone defined in [move staging](migration.md#stage-and-verify). The tombstone
reserves the original round ID and has no live references or media projection.
Keep the original
receipt ID for `media_round_deletion_get`, replay reconstruction and retirement.
When no active deletion projection applies, read the latest scoped receipt by
descending `storage_order`, as Swift reads by descending rowid.
Ticket cleanup keeps a separate, scoped ticket FK. An already-deleted round
stays terminal and cannot acquire new live references. Retained descriptor pages
are scoped to their parent receipt. Reassemble only the activated page generation
in contiguous item order, preserving the original first-reply state and initial
file descriptors. A mismatch refuses reconstruction. Retirement scrubs eligible
bodies and preserves the stable receipt and its typed subject.

Protect cleanup rearm and proof publication with the backup/cleanup fences.
`legacy_backup_seen_rowid` is audit history. Keep retry state on the exact job or
descriptor page named by the source key. Pages within one job can differ. A new verified independent
generation gets the next `cleanup_backup_proof_order` value in publication order
under the backup publication fence. Jobs and pages track the last ordinal they
observed in `last_backup_proof_order`. The FK may resolve to a complete,
retiring or retired generation. Only `cleanup_backup_generations` supplies
candidate ordinals. Check the exact independent locator and fences before
using a candidate. A retiring row holds the same ordinal while the admitted
prune reconciles. A retired tombstone keeps the ordinal and verification
timestamp and clears the manifest locator. Neither state is eligible for
backup reads, restore or cleanup proof. A newer verified generation can rearm the
source-eligible backup-related hold once under the receipt fence; the partial index
`storage_job_items_backup_wait_idx` finds the items that wait (CL-696). Before removing
bytes, verify the exact object and pin the independent proof. The legacy
unavailable-copy retry still follows the source's one-time rule. Record its
consumption under the same receipt fence and retain consumption across import.
Keep transient failures and media reader-hold recovery on their own source rules.

`installation.backup_keep_count` is a non-null integer of at least 1 with a
default of 2. Update it under the backup fence through the owner's signed
`backup_retention_set` command. The same fence protects prune admission and
binds the count to the reviewed digest. Verified publications and decreases
queue automatic pruning. Keep `backup_retention_confirmations` as history
from the old rule. Its records never set the installation count.

### Epic deletion

Maintain the structural reference index (originally `epic_incoming_refs`, retired to the compact L3 tables in CL-803) with every structural record and event insert, edit,
delete or scrub in the same transaction, including projectless/foreign sources and
nested object keys and string values plus typed identity fields. Index byte-exact
refs, excluding command result snapshots as in Swift. Compare full UTF-8 bytes
with no normalization, substring or case folding. Skip empty or over-512-byte
tokens and any other token provably outside the target ID domain. A long field
within a provable payload can coexist with a valid reference elsewhere in that payload.
Server lifecycle values are outside that domain. `objects.retain_until` is
`closed_at + closed_days`, written only by the retention triggers, so its value
is masked out of the object's reference document. Its column name stays a token,
like every column name (CL-693). A record update that keeps the source, its
project, every key and every string value (only numbers, booleans or masked
columns change) keeps its index rows without a rebuild. Closing a ticket
therefore costs no index work per managed object. A row with a detached
payload, or a document over the 2,000,000-byte bound, is always re-indexed.
Because a later update re-indexes a row only when a key or string value
changes, a migration that adds a column to an indexed table must re-index
the existing rows of that table itself.
Use Swift's 2,000,000-byte bound on each logical record/event payload
before splitting or indexing. Validate the original UTF-8 JSON size at import.
Mark invalid or oversized sources in `epic_unproven_sources`. An explicit
repair or authorized retirement can clear that marker with reindexing.
Take a shared lock on
`epic_reference_fence` before any such write. For a deletion or index proof/rebuild
take it exclusively. Storage-job headers and items are outside the index, and every
writer of them takes the shared lock too. Each table has its own GIN token index
(migration 070221, CL-696): `reference_tokens` keys every string value and object key
of a header document (`storage_job_document`, every column, times in UTC) or an item
descriptor by its 64-bit `hashtextextended` value. A retention proof probes these
indexes under the exclusive lock and walks only the candidate documents for exact
matches, so it never reads every job or item. A migration that adds a `storage_jobs`
column must also rebuild `storage_jobs_reference_idx`, because the new key changes every
header document. Both indexes hold only the documents of retained jobs, the kinds other
than `ticket_object_delete` and `ticket_cleanup_pass` (migration 070223, CL-698). Each item's
`reference_match` records whether its job is retained. A trigger sets it from the job's
kind on every item write and again when a job's kind changes, so no writer can store
another value. The match passes the target keys through a materialized CTE. A folded
key list made the planner estimate nearly every row for a wide target set and tokenize
every document instead.
A closed-ticket purge matches command receipts at a snapshot before it takes the
exclusive lock. Under the lock it rereads only the receipts whose command or operation
rows were written since that snapshot's xmin, plus the receipts the snapshot matched.
Each command and operation row keeps its last writer in the indexed `write_xid`
(migration 070224), which a trigger sets on every insert and update, so the reread reads
only recent rows. A sequence number could not serve: a writer can draw one before the
snapshot and commit after it. The purge finds the events it scrubs through this index
(events whose row names a purged key, and unproven events), then applies the exact
entity and payload match to each one. A purged key that is a retired Epic target fails
closed (CL-682). Migration `070229` (`retention_and_bulk_read_indexes`, CL-691 batches
B1/B5) adds ten partial or composite indexes (index-only; no new tables, triggers, or
role-grant changes) for ticket ownership walks (`workflow_records_task_idx`,
`workflow_records_parent_scope_idx`, `human_requests_task_idx`, `handoffs_task_idx`,
`object_references_ticket_idx`), active GET reader checks
(`transfer_grants_get_object_idx`), operation-intent receipt scans
(`operations_intent_idx`), missing-object capture lookups
(`object_references_capture_idx`), media-deletion history events
(`events_media_kind_idx`), and project-export media storage jobs
(`storage_jobs_media_owner_idx`). The compact L3 layout below replaces `epic_incoming_refs`
in stages (CL-712 [layout study](reference-index-layout-study.md) section 6; earlier designs:
[epic-reference-index-design.md](epic-reference-index-design.md)).
Migrations `070243`-`070247` (CL-769, phase A of the
[layout study](reference-index-layout-study.md) section 6) add the compact L3 layout next to
`epic_incoming_refs`, which both layouts keep equal and which readers use until the reader
switch below moves them.
L3 stores each target string once (`epic_ref_targets`), each source once with a bigint ID
(`epic_ref_sources`, keyed by project, kind and source like the old unique index), each
distinct JSON key set once (`epic_ref_shapes` with `epic_ref_shape_keys`) and one
`epic_ref_edges` row per remaining string value, indexed both ways. A source's edge set is its
shape's keys plus its edge rows. `index_epic_reference_source` writes both layouts in the same
call under the same shared `epic_reference_fence`, and the move importer's Epic proofs write
both in one statement. Rows written before the migration reach L3 only through the
operator-run backfill, which copies each source's exact `epic_incoming_refs` set, and the
validation compares the two layouts source by source; `epic_ref_layout`, `epic_ref_backfill`
and `epic_ref_validation_runs`/`_diffs` record that state and start empty. Commands, throttles
and rollback (`epic_ref_l3_disable`, `epic_ref_l3_rebuild`, `epic_ref_l3_retire`):
[reference-l3-backfill.md](../../deploy/nalgrove/reference-l3-backfill.md). Move verification
requires L3's per-source proof to equal the verified `epic_incoming_refs` proof.
Migration `070254` (CL-782) fixes the phase A review advice: a backfill run stops when L3 is
rebuilt, retired or disabled under it (it never stamps an emptied L3 complete), a reindex that
leaves a source without keys and values removes its L3 row, new dictionary strings are inserted
in bytewise order (no 40P01 between writers adding the same strings), and only the migration
role writes the four rollout tables (the deploy grant block repeats the revoke).
Migration `070255` (CL-782, phase B) adds the reader switch `epic_ref_layout.readers` (`l0` by
default) and `readers_since`. Every reader reads through `epic_refs_to(target)` (who names one
string) or `epic_refs_from(kind, source, project)` (what one source names): SQL functions the
planner inlines into the calling statement, with one arm per layout behind a one-time filter on
`epic_ref_reads_l3()`, so each statement probes exactly one layout through its indexes. The
readers are the Epic deletion proof, `clear_object_reason` (`070256` splits it into named branch
predicates), the media deletion edges, the retention history candidates, purge edges and object
inventory, the automatic clear candidate and the cleanup schedule. `epic_ref_set_readers('l3')`
refuses (55000) unless L3 is maintained, its backfill completed and the latest finished
validation passed against that backfill; `epic_ref_set_readers('l0')` is the instant rollback
(no deploy, L0 is still written). A validation that fails, `epic_ref_l3_disable()`,
`epic_ref_l3_rebuild()` and `epic_ref_l3_retire()` also send readers back to L0, and a rebuild
restarts the L3 identities. Migration `070257` (phase C, first step) adds the retirement gate:
`epic_ref_retire_l0(soak)` records a receipt in `epic_ref_retirement_receipts` only when readers have
used L3 for the soak (default 7 days, at least 1), the latest finished validation passed on the
current backfill and started after the move, and a verified complete backup generation finished
after it; otherwise it refuses (55000) and names what is missing.
Migrations `070258`-`070261` (CL-803, phase C retirement) stop all L0 reads and writes and drop
`checklist.epic_incoming_refs` and its indexes (instant inside the deploy fence). On any
populated store, `070258` refuses (`SQLSTATE '55000'`) unless `epic_ref_retirement_receipts`
has a row and `epic_ref_l0_retirement_check()` passes for the receipt's soak (default 7 days,
at least 1 day); on a brand-new empty store it proceeds cleanly while keeping `epic_ref_layout`
and rollout tables empty (`move_verify` `empty_relations`). `070258` adds metadata-only
`epic_ref_sources.val_digest` (no index rebuild inside the fence) so unchanged re-indexes skip
dictionary/edge work (`epic_ref_l3_add_values` clears `val_digest` on existing sources), replaces
`epic_refs_to`/`epic_refs_from` with pure inlined L3-only SQL (fencing both `epic_ref_edges` and
`epic_ref_shape_keys` source lookups via `OFFSET 0`), and streamlines `index_epic_reference_source`
and `maintain_epic_reference_row` for steady-state L3-only writes. `070259` keeps L0-dependent
backfill and validation helpers valid via dynamic SQL after the drop and refuses disabling or
resetting L3 while L0 is absent. `070260` adds the tested online L0 rollback rebuild from L3
(`epic_ref_l0_rebuild_prepare()` recreates `epic_incoming_refs`, its unique constraint, target
index and mirrored grants and installs layout-aware dual writers via `epic_ref_install_dual_writers()`;
`CALL checklist.epic_ref_l0_rebuild_run(...)` copies L3 sources in resumable throttled batches under
`epic_reference_fence` with a 200 ms `lock_timeout`; `epic_ref_install_dual_readers()` installs
L0-capable readers once `epic_ref_set_readers('l0')` confirms a passing latest validation against
the completed rebuild). `070261` updates `epic_ref_target_ids` (using `JOIN unnest` for index-only
dictionary lookups at scale), updates `epic_ref_set_readers` and `epic_ref_l0_retirement_check`,
and adds orphan dictionary and shape garbage collection (`epic_ref_gc_orphans_step`,
`CALL checklist.epic_ref_gc_orphans_run`) under `epic_reference_fence FOR UPDATE` with a 200 ms
`lock_timeout` and conflict retries. `move_verify` `REFERENCE_PROOFS` now reads directly from L3.
A writer after deletion rechecks retired Epic/event IDs and
refuses a new live reference to a removed target. An earlier writer is visible to
the deletion. Incomplete, oversized or unprovable indexing fails closed. Migration `070233`
(CL-706) retires the `payload_too_large` rows move import wrote for oversized storage jobs
once it proves that no document of the job (header, items, descriptor pages and the
detached `legacy_payload_id` body) names an Epic, an Epic's own history event or a retired
target. A detached body that cannot be read back exactly keeps the row.
A retention proof still proves each `payload_too_large` record against its own targets. It
keeps what one exact read of the record proved in `retention_record_proofs` (migration
`070234`, CL-713): the record's family and ID, which must still hash to the source ID; the
payload's ID, size, SHA-256 and part count; a fingerprint of the part row versions; the
extraction version; the 64-bit token hash (SHA-256 prefix) of every decoded JSON string of 1 to
512 bytes in the body, under a GIN index; and the body tokens an exact read matched. A plan reads
each source's envelope exactly and probes its targets' hashes. It reads a body again only when a
target's hash is in the proof and no exact read of that same body has matched the target, or
when any of those facts no longer describes the current record. A target outside the extracted
domain always reads the body. An unbound source is resolved from the payloads over 2,000,000
bytes (`payloads_oversized_idx`), not from every row of the five record families. The planner
writes proofs in a savepoint, only while the installation is writable, and skips (never waits
for) a proof another transaction writes (advisory lock 713). Proofs are derived. Move import
leaves the table empty, and the planner deletes proofs whose source is gone. A missing, stale or
unreadable proof means an exact read. An invalid body still refuses with `PURGE_LIMIT`.
Prescans save and delete proofs without the corpus fence, and under READ COMMITTED each
statement of a fenced pass has its own snapshot. A page therefore reads the target hashes in the
same statement that confirms each trusted proof is still the proof the page read (extraction
version, payload ID, digest, part fingerprint). It never treats a missing confirmation as no hits:
an unconfirmed source is read exactly (CL-713 rework). A fence that reuses its own prescan
compares each prescanned record's envelope digest and payload identity, but not the part
fingerprint. That check reads no `payload_parts` under the corpus fence (CL-680), and the prescan
compared the fingerprint moments before.

Within 250 ms and at most 10,000 own history events, prove no current tickets
(`EPIC_HAS_TICKETS`), no prior members or member events (`EPIC_HELD_TICKETS`), and
own event kinds drawn only from `epic_created` and `group_edited`.
Require exactly one creation and one retained edit per revision increment. Missing or
incompatible history, unsafe index or exceeded bound yields `EPIC_HISTORY_UNPROVEN`.
Each attempt runs its proof under that 250 ms budget while it holds the reference fence.
Scheduling or I/O stalls can spend the budget without proof work, so an attempt that runs
out of budget or hits its statement or lock timeout rolls back to a savepoint, releasing the
fence and any partial deletion, and repeats the whole proof. After three spent attempts the
deletion returns `EPIC_HISTORY_UNPROVEN`; every other refusal is final at once (CL-702).
Exclude only the Epic's own scoped row and events from the incoming-reference proof for its
ID and each of those event IDs. A foreign or projectless structural reference yields
`EPIC_REFERENCED`. On success, remove only the Epic and its own events, reserve their
IDs, and emit a project `epic_deleted` audit event in the same transaction. Its ID
reference is typed historical provenance and never reopens a retired target. Do not
silently shorten the proof with retention. Keep its history while the proof is needed,
or explicitly mark the proof unavailable and refuse Epic deletion.

The deletion path inside that budget: lock the fence exclusively, read the Epic and at most
10,001 of its events, and prove the references with `epics/delete_proof.sql`. That statement
refuses first on any `epic_unproven_sources` row, then probes each key alone through
`epic_refs_to` (originally `epic_incoming_target_idx` in CL-768, moved to L3 in CL-782/CL-803). Then delete the history events in one statement, delete
the Epic row and reserve every proven key in `retired_epic_targets`. Deleting the events does
no per-row index work: migration `070251` (CL-776) keeps `epic_ref_row` on `events` for INSERT
and UPDATE only. Its statement trigger `epic_ref_gone` (AFTER DELETE, transition table `gone`)
groups the deleted events by project. For each project it calls `epic_ref_forget_events`, which
removes exactly what the row trigger removed for each row: the sources'
`epic_unproven_sources` rows and their `epic_ref_sources` rows with their `epic_ref_edges`
(plus `epic_incoming_refs` only while live L0 write-through is enabled for an online L0 rollback
rebuild). It uses one statement per table, so each
statement walks the unique (project, kind, source) index once for all the sources; the NULL
project scope has its own statements. Deleting 10,000 history events (70,000 L3 edges) takes
about 0.1 s instead of 0.4-2 s, so a 10,000-event Epic deletes in
about 0.18 s of its 250 ms. Like `epic_ref_lock`, the statement trigger sits on the partitioned
parent. Every event writer goes through `checklist.events`, and partitions are only dropped
whole (event retirement). Every other table, and event inserts and updates, keep the row trigger.
An event's identity (`id`, `seq`, `occurred_at`) never changes once written: `event_ids`
reserves it, `seq` orders the log and `occurred_at` picks the monthly partition. Migration
`070253` (CL-798) makes that a rule. Its statement trigger `event_identity_immutable` (BEFORE
UPDATE OF those three columns, on the parent) refuses any UPDATE that names one of them, even
with an unchanged value, with SQLSTATE 23514. Such a change could move the row to another
partition, which PostgreSQL runs as a row DELETE on the old partition. `epic_ref_gone` never
sees that DELETE, so the old source's references would stay behind. An UPDATE issued on a
partition must keep the row inside it, so moves only happen through the parent. A row trigger
would lock every updated event before checking its columns (one more WAL record per row). The
statement trigger leaves inserts, deletes and the payload, visibility and entity scrubs
untouched.

### Ticket search

Use Swift-compatible locale-sensitive case-insensitive substring matching on the exact
same field order and separators as `TicketPageRead.swift`. Worker text is title, brief
then key. Owner text is title, key, brief, owning project name and the original-order
eligible ticket-note bodies from the same scope. Evaluate owner Triage key, name, purpose
and project name where that view includes Triages. Derive note and membership sets
before text search; content outside that caller's authorized project, subject or conversation gives
no candidates, rows or counts. Apply the same predicate to all page/count projections and preserve
the source scope before facet filtering and Triage header/member ordering.

The predicate is `ticket_contains`: ICU `LIKE '%query%'` under the locale's
level-2 collation (`ticket_search_default`, `_turkish` or `_azeri`). PostgreSQL
evaluates that `LIKE` by comparing every start and end position, so its cost grows
with the square of the text length (CL-570). Worker, owner and Triage text all use
`ticket_matches` from migration `070222`, which returns exactly the `ticket_contains`
result and only compares bounded pieces with ICU. `ticket_search_plan` runs once per
query:

- `ticket_search_ascii` finds the only ASCII text equal to the query under the
  collation, or none. Printable ASCII, tab and line breaks each have one collation
  element, and two of them are equal only as a case pair (I and i differ in Turkish
  and Azeri). `ticket_search_ascii_parse` adds one character at a time while
  `prefix || c <= query < prefix || c || U+FFFF` (U+FFFF has the largest primary). It
  stops at the first non-ASCII element and costs about the square of the ASCII text
  it builds, so it only parses single characters and short pieces.
- When the query, or its NFC form (I+U+0307 becomes İ), equals its characters joined
  by the ignorable U+034F, which blocks contractions, each distinct character is
  parsed alone and the first without an equivalent ends the search. Otherwise the
  query is cut at the first boundary 64 or more characters on where U+034F changes
  nothing, testing each boundary once, and each piece is solved the same way. That
  is at most one O(length) comparison per character: at most 16 million element
  steps for the 4,000-byte query limit, and 0.14 s measured when every boundary lies
  inside one contraction. Only a query with no safe cut reaches the quadratic parse,
  and that parse stops at the first non-ASCII element. A result from cut pieces is
  checked again against the whole query.
- `ticket_search_gaps` counts the space characters (U+0020, U+00A0, U+1680,
  U+2000–U+200A, U+202F, U+205F, U+3000) in the query's NFKD form. Only these
  characters carry the space primary.
- The plan names the wide characters that a match outside the folded substring
  check must contain. The 16 single spaces and `…` (equal to `...`) carry only ASCII
  elements and are in no contraction except U+FDD1 U+00A0, whose U+FDD1 is wide
  itself. They are skipped, and `…` stays wide only when
  the ASCII equivalent contains `...`. With an ASCII equivalent, punctuation such as
  `– — ‘ ’ “ ” × → · §` can never be in a match, so it is skipped too.

Then for each text:

- A match made only of ASCII and single spaces is a literal substring of the
  nonempty text after the same fold, which also maps single spaces to U+0020.
- Any other match contains a wide character and at most `gaps` ASCII spaces. One
  regular expression split and match list give the wide words. Wide words at most
  `2 * gaps` words apart chain into islands, each with `gaps` words of context on
  either side. Islands are disjoint substrings that hold every such match, and a
  single-word query checks the wide words alone.
- An island of up to 128 characters gets one `LIKE`. A longer one goes to
  `ticket_search_sequence` when both texts have plain spaces (no U+FDD1 U+00A0) and the query has at
  least two. There, a match's pieces are a word suffix, whole words and a word
  prefix, an ignorable first or last piece matches at the space, and the first
  failing piece stops each candidate. Otherwise a longer island goes to
  `ticket_search_windows` (the cheapest of separate windows, merged windows or the
  whole island) when its windows cost less than one `LIKE`. Islands never cost more
  than comparing the whole text.

The owner view reads each ticket's eligible notes through `messages_owner_search_idx`.
It no longer rescans a materialised note list once per ticket. Text without ASCII
spaces (for example Chinese or Japanese) still compares whole space-free words, as
before. Long phrases with a spacing accent (`´`, `¨`) on text dense with non-ASCII
characters cost about as much as the original comparison. On 13 MB of owner notes
(near the 10,000-note budget), ASCII and single-word queries take about 0.15 s. A
two-word typographic query takes about 0.7 s and a four-word typographic phrase about
1.0 s. Note visibility and the owner note budget are unchanged.

Use a non-lossy scoped fallback using project/status/ticket, membership and note
indexes. The `ticket_search_grams` candidate index may narrow the scan only for
a matcher profile with a proved no-false-negative fold and a complete published
index for the exact authorized source text. Verify all candidate hits with the
original predicate. Short, locale-ambiguous, incomplete or otherwise unsupported
folds use the scoped fallback. Perform projection and counting in one snapshot with
bounded scan/stream pages. Before aggregating note bodies, measure the eligible candidate
rows for a nonempty owner search. Refuse with `RESULT_TOO_LARGE` above 10,000 notes
or 16 MiB of note text including separators. Confirm ICU behavior against the Swift locale
fixtures, including normalization, punctuation, composed accents and internal substrings.
Version the matcher and order with the cursor.
[ICU string search](https://unicode-org.github.io/icu/userguide/collation/string-search.html)
checked 1 December 2026.

Keep `storage_order` on projects, tickets, note messages, statuses, tags, Epics,
Triages, requests and deliveries. Use the globally ordered indexes for each facet
array and the Overview's first three open request rows across selected projects.
Use one predicate for its preview and count. The `session_projects.inbox_ordinal`
index records the eligible project's enrollment position. Within each visited
project the inbox keysets on `deliveries.storage_order` under one scoped snapshot.
See [compatibility projections](api.md#swift-ticket-history-and-inbox-projections).

## Events and notifications

Use UTC month range partitions. The migrator creates the historical month set before
bulk import from the manifest time bounds. Server startup and a bounded monthly
maintenance pass ensure the prior, current and two future partitions exist. An empty
default partition catches a provisioning mistake. A row in the default blocks readiness
and requires operator repair before continued admission. Do not route an unparsed
import timestamp to it.

Swift-era imports keep `entity_kind` NULL. Event fences read O(1) per-scope watermarks
and retained counts from `event_fence_counters(project_id, family)` (migration `070228`,
CL-691 B3), using `project_id = ''` for installation-wide events (`events.project_id IS NULL`)
and `family = ''` for all events regardless of `entity_kind`. Each row keeps monotonic
`max_seq`, `project_max_seq` (`visibility = 'project'`), `owner_max_seq` (`visibility IN
('project', 'owner')`) and exact retained `event_count`, maintained in the single
`write_events` allocation statement and decremented on Epic event deletion and monthly
partition retirement. The partial covering index `event_fence_counters_all_family_idx`
serves `family = ''` reads (board capture fences and diagnostics event counts). The
CL-690 partition indexes `events_kind_scope_idx (project_id, entity_kind, (-seq)) WHERE
entity_kind IS NOT NULL` and `events_scope_newest_idx (project_id, (-seq)) INCLUDE (seq)`
remain available for backfill and capture probes. Event catch-up reads prune monthly
partitions through `event_ids` (`occurred_at`, `seq`). Message pickup, history and
request-search reads use partial indexes (`messages_pickup_order_idx`,
`messages_delivery_omissions_idx`, `messages_epic_idx`, `messages_conversation_idx`,
`messages_human_request_idx`); live session lookups use `agents_roster_current` and
`sessions_live_machine_idx`; and ticket relation reads probe `relations_source_idx` and
`relations_target_idx` via `UNION ALL`.

The final transaction section locks `installation`, allocates consecutive internal event
numbers, inserts `event_ids` plus `events`, updates `event_head` and sends the notices.
Take this lock last. Perform no domain reads, lock discovery, queue leasing or I/O after
the event clock is locked. Because allocation is serialized through commit, a subscriber
cannot skip a later commit with a lower event number. Import stages legacy sequence
with its original event ID and sets the head to the greater of the maximum retained
sequence and the SQLite allocated `sqlite_sequence` high-water. Keep deleted tails
and gaps unavailable for allocation. Public
history projections preserve durable records with their existing policies. Partitioning
does not itself authorize expiration. The trusted verifier records an exact-month
retention and restore approval in `event_partition_retirement_approvals` under
migration authority. It checks history policy and that the selected backup contains
the month. Each record binds the installation server and incarnation, UTC month,
verified backup ID and approved event head. The API role can call the maintenance
function. The following fields establish retirement authority.

| Proof | Fields read | Write authority |
| --- | --- | --- |
| `event_partition_retirement_approvals` | `month_start`, `server_id`, `incarnation`, `backup_id`, `covered_head` | Migration owner. Partition maintenance consumes the matching approval. |
| `backup_generations` | `id`, `state`, `verified_at`, `completed_at`, `applied_event_head`, `manifest_object`, `manifest_sha256` | Migration owner and recovery worker. The API can update the listed backup metadata columns in the runbook. |
| `objects` recovery rows | `id`, `sha256`, `bucket_role`, `state`, `provider_version`, `bucket`, `object_key` | Migration owner and recovery worker. The trigger checks the old and new row on writes involving `operator_recovery`, using its `EXECUTE` grant to identify backup authority. Ordinary object writes and dump reads keep their existing grants. |

The maintenance function requires a writable installation and the exact attached
UTC child. The month must have ended at least 48 hours before the database clock.
Under the admission fence it locks the event tables and the proof. The selected
backup must still be complete and verified, with its matching recovery manifest
available. The live state checks use `installation` (`singleton`, `server_id`,
`incarnation`, `admission_mode`, `event_head`, `event_floor`, `event_window_epoch`),
`promotion_boundary.promoted_at`, the presence of default-partition rows, and
`events.seq` and `events.occurred_at`. The runtime and recovery roles maintain
operational state and publish events under their existing grants. The migration
owner controls the partition attachment, bounds and function. Every event in the month must be
covered by the approval, backup and installation heads. The function consumes the
approval with the drop and publishes the stream fence in the same transaction.
Empty months leave the fence intact. An absent month with valid identity, age and
verified backup is a no-op. Keep past event IDs reserved. Retain at least 48 hours
of usable stream history and reset expired, purged or invalid cursors independent
of history retention. Advance the floor only for a proven contiguous
sequence prefix with no surviving required event below it. A UTC partition may contain
late/backdated events at higher sequences; don't infer a prefix from time. A non-prefix
hole leaves the floor at the last proved prefix and atomically bumps
`event_window_epoch`; seal it into stream cursors and reset earlier epochs. The same
epoch rule covers retained-window scrubs that require a reset. Authorize every catch-up
page and heartbeat under current scope, including designation revision/grant changes.
Never send raw event allocator state.

Keeping the same incarnation across a switch requires both the all-commit frontier
and every published cursor frontier, as defined in
[database switch and recovery](cache.md#database-switch-and-recovery). An event
head does not prove receipt commits or prove which window clients already saw.
Fence admissions on an unproved switch. Explicit recovery rotates incarnation,
command admission and cursor authority. The command table and UUID reservations
cover retained IDs only. A first execution requires a valid proof for an ID
generated by the current issuer, including after re-enrollment. Reconcile
unknown effects before dispatch and leave unproved effects fenced.

Use a dedicated connection and `LISTEN checklist_changes` for committed cache/SSE
wakes, and `LISTEN checklist_jobs` for durable queue wakes. Job workers also
`LISTEN checklist_job_ready` (CL-714): trigger `worker_job_ready` on `worker_jobs` sends
the kind of each job a commit leaves `ready`, so a worker wakes only its lanes of that
kind; it sleeps until the next due `available_at` or `lease_until`, so a lost wake costs
only latency. Apart from that job kind, `NOTIFY` carries no data;
emit at most once per channel per commit. Local work is live with no listeners.
On connect, subscribe then read the head. On reconnect, flush decoded cache and reload
the durable head/window. A 15 s stream heartbeat reconciles the durable head. Do not
hold a transaction while awaiting network output. Visibility checks are applied before
event delivery, and cannot read beyond the same snapshot's allocated head.
[PostgreSQL 19 NOTIFY](https://www.postgresql.org/docs/19/sql-notify.html) checked 1 December 2026.

## Validation

The phase-2 schema check is `psql -X -1 -v ON_ERROR_STOP=1 -f docs/server/schema.sql
"$DISPOSABLE_DATABASE_URL"`. Query `pg_partition_tree('checklist.events')` and verify
key uniqueness, active-claim/membership conflicts and positive increments in a fresh
disposable DB. The store packages add focused race tests and `EXPLAIN (ANALYZE, BUFFERS)`
for hot projections, queue claims and scoped cleanup. Preserve SQL result order and
decode byte limits at the service boundary.

Migration `070230_schema_hygiene_fk_indexes.sql` (CL-691 Batch B4) adds idempotent FK/lookup
indexes across large child tables (`backup_capture_locators`, `storage_job_items`,
`commands`, `operations`, `storage_jobs`, `auth_tokens`, `messages`,
`auth_challenges`, `reservation_path_prefixes`, `objects`/`attachments` children, and all
`payloads` FK children for `discard_unowned`) and refines `fence_retention_reference()` to
take an indexed direct path for `object_references`/`object_id` holds. All cataloged SQL
statements and schema functions are validated on production-shaped PostgreSQL 19 statistics
by `checklist-difftest --test sql_plans` (see
[SQL plan build guard](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691)).
