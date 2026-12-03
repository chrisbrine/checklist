# Move and recovery

Phase 7 implements a repeatable move on an owned consistent copy. Phase 10 admits
production writes once the operator and owner accept its evidence. The Swift source
remains authoritative before that point. No dual-write. Preserve a signed known-good
bundle, the original database generation and exact managed files for rollback.

## Export format and inputs

Use the Swift service's verified, filesystem-inclusive backup path or a packaging
procedure that takes its write/storage fences and proves the same manifest. A copied
active SQLite file, page count or SQL-only rehearsal is insufficient. Rehearse the
full startup/pre-upgrade backup path with the exact staged source and actual retained
families on the owned copy. Read backup SQLite in immutable mode and use the required
`checklist_storage_v2` collation. The exporter pins a verified root descriptor and traverses every component using
descriptor-relative no-follow/type checks. Verify and copy the same open descriptor.
Reject swapped/symlinked ancestors, unexpected file types, and paths outside the
verified root. Fence filesystem mutations and finalize or record unknown native
effects before capture.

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
Each family has table/type label, counts by disposition and hash of the ordered logical
records. Each NDJSON line is versioned
`{key,revision,disposition,source_ordinal,source_epic_payload,body}` in RFC 8785
canonical JSON, LF terminated with no extra whitespace. Decimal strings carry SQLite
64-bit integers that could exceed the interoperable JSON integer range. For each
order-bearing family in the [mapping](data-mapping.md#sqlite-tables),
`source_ordinal` is the exact signed decimal `records.rowid` from the same fenced
snapshot. Include it in the family hash and validate uniqueness across those rows.
For other lines it is null. For source records and events, attest
`source_epic_payload` as `valid`, `invalid_payload` or `payload_too_large` on the
original logical JSON before canonicalization, redaction or splitting. Use the
2,000,000-byte source limit. Mark any retained source that cannot support proof;
an unsupported record still stops import under the normal disposition rules.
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
   Journal each imported family and object by stable source digest/locator; a repeat
   with the same sealed manifest resumes incomplete batches. Changed content refuses.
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

Keep the quarantined target on a failed verify. A retry uses original IDs and exact
manifest. Do not mutate or repair the input copy. No destructive promotion step applies
to an unverified target.

## Rehearsal, cutover and rollback

Record wall-clock and monotonic times for freeze/drain, protected capture, export,
object copy/verify, DB import, target verification, re-enrollment and first successful
answer. Count bytes/rows, largest parts, S3 retries, RSS and offline duration on the
actual-size owned copy. Use that measured result to propose the phase-10 window.
A pre-seed can pre-copy immutable object digests before the freeze; validate the
final captured set and hash after freeze. The acceptance window starts when the
first Swift mutation is refused and ends on the first production answered call
and authorized agent reconnect. Bound each command and keep failure fallback tested.

### Promotion journal

Before taking the final protected capture, durably fence source writes and external
dispatch. Drain or reconcile admitted source work. Keep an out-of-store source fence
marker under the operator's ownership with snapshot lineage and a unique fence ID.
Enforce read-only protection on the exact preserved source store and prevent old
service, launchd, shim or maintenance startup from bypassing it. Verify after a
source restart. Record the exact marker and snapshot digest on the target before
it leaves importing. Keep target semantic writes and external dispatch fenced
while in read-only setup. Setup allows only explicitly listed credentials, health
and migration bookkeeping. It cannot deliver messages or change business state.

Promotion locks `promotion_boundary`, verifies the durable source fence, approved
snapshot, immutable verification and owner decision, and atomically sets the
promotion time and target writability for that incarnation. A crash resolves from
the persisted mode and matching source fence. Never infer a writable target from
client configuration. Every target semantic write marks `semantic_write_seen` in
its committing transaction. Each external dispatch must first commit the
`external_effect_admitted` mark with its intent, before any provider or object
effect that changes user state. These monotonic flags cannot be reset by restart
or restored ambiguity. A later primary switch within the same incarnation requires
proof of every committed transaction and every published cursor frontier, including
lost command replies. Cutover flags or event head alone cannot supply that proof.
Use the fenced explicit recovery path and rotate incarnation, command admission
keys and cursors when proof is missing. Reopen writes only under the new
command admission proof gate. See [database recovery](cache.md#database-switch-and-recovery).
Check boundary state before worker lease/admission and
before any effect. A signed answer with a lost response still crosses the boundary.
Document the first production call and authorized agent reconnect.

### Rollback cutoff

For possible pre-write rollback, durably fence target admission and dispatch first.
Drain target transactions/workers and prove that both boundary flags remain false,
there is no prior admitted semantic or external effect and the unchanged source
snapshot/fence still matches. Keep the target fenced before reopening Swift. Restore
only the preserved source admission and deliberately reconcile old pending effects.
Verify one successful legacy call. With either flag set, uncertain effect, missing
journal or unavailable proof, keep both sides fenced and fix forward on the canonical
target. A return to Swift then needs a separately approved and tested reconciliation
of new records/files/receipts or explicit owner acceptance of exact loss. The
uncertain-effect rule includes imported deliveries that remain quarantined without
a native effect-attempt record. Keep
the pre-upgrade backup and rollback material until verification of the upgraded
installation. Then apply the [backup count and holds](objects.md#backup-and-migration).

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
its bytes on resume and promotion. A changed input needs a separate destination.
Within a family, binary COPY sends bounded buffers in one transaction. The digest,
ordered identities, counts and final event head must agree before that family
commits. A restart rereads completed source streams and resumes with the first
uncommitted unit. A large interrupted family is reread from its start.

Set `staging_budget_bytes` in the private operator profile. Provision isolated
PostgreSQL and Garage volumes with independent capacity limits and leave headroom
for PostgreSQL WAL, indexes, temporary files, and Garage's storage overhead. The
importer checks the combined estimated first-pass cost and persists a charge before
each COPY, projection and upload attempt. The account includes raw and projected
rows, indexing and spill allowances, staging objects and each final scoped copy.
Retries keep their earlier charges even when a failed write left no visible object
or row. A charge that would reach the limit is refused before the write starts.

Managed bytes stage under `system/imports/<incarnation>/<manifest-sha256>/<sha256>`.
The importer opens the source read-only under a pinned directory. It reads back
a staged S3 object to verify its length and digest before recording progress.
A restart can adopt an already verified copy at that exact key. Unexpected
bytes at a reserved key require reconciliation. Multipart uploads use parts of at
most 8 MiB. The importer commits the exact upload ID before sending any parts.
A retry aborts an incomplete recorded upload before it starts a new attempt. A
failure between the multipart create and journaling can leave an empty upload.
The importer finishes final object transfer and verification before taking the
projection transaction. Projected references derive from verified source scope
and inventory and require a matching final object journal entry.

Application projections and the promotion boundary commit in one transaction.
Unknown or unrepresentable business data leaves the destination importing.
The importer records a separate projection digest for the independent verifier.
The independent verifier signs the target graph digest, the exact source fence
digest and all capture and destination identities. Two different public keys
must validate that receipt and its exact owner approval. During promotion the
importer holds a shared lock on the source fence marker and verifies the current
owner signing key in PostgreSQL. Failed verification leaves the target
unpromoted. The importer has no source write handle.

The private recovery worker may pass independently verified restored PostgreSQL
and managed bytes to the application recovery boundary after isolating and
durably fencing the database. Recovery records the backup and verification
digests, rotates the incarnation and epochs, and fences the restored credentials,
sessions, claims and leases in one transaction. Fresh external key files, enrollment
and an approved reopening are separate operations.
