# Managed objects

PostgreSQL owns identity, authorization, versions, references, holds and retention.
Private Garage 2.6.0 stores live object and portable export bytes. Use abstract exact-version locators. If a backend
cannot select its own immutable version, the key must be unrepeatable and immutable
for the entire life of the locator. Verify both contracts before using either.
No design step relies on S3 object tags or enumerating a bucket to decide ownership.
The [phase 1 result](object-store-comparison.md) chose Garage. Its pinned
[S3 compatibility matrix](https://github.com/deuxfleurs-org/garage/blob/v2.6.0/doc/book/reference-manual/s3-compatibility.md)
was checked 1 December 2026.

## Buckets and keys

Use separate private managed, portable export and quarantine bucket roles.
Provision distinct bucket aliases. Operator recovery uses a private filesystem
root and the logical locator namespace `checklist-recovery`. Only the maintenance
identity may copy, finalize or remove managed versions. Only the recovery worker
has access to the backup root. The client signer and edge proxy
forwards only the exact transfer routes. Retention, ownership, holds and artifact
types live in PostgreSQL. Garage 2.6.0 provides prefix lifecycle and does not
provide S3 object tags. Use neither tag APIs nor tag-based lifecycle or policy.

| Bytes | Key |
|---|---|
| Ticket objects | `projects/<project>/tickets/<ticket>/<kind>/<series>/v<version>/<name>` |
| Shared objects | `projects/<project>/shared/<kind>/<series>/v<version>/<name>` |
| Upload staging | `staging/<upload-id>/<name>` |
| Protected Trash copy | `trash/held/<UTC-yyyy-mm-dd>/<object-id>/<intent-id>` |
| Released Trash lifecycle prefix | `trash/expire/<object-id>/<intent-id>` |
| Portable export in `checklist-exports` | `portable/<export-id>/<part-id>`, including the portable manifest |
| Operator recovery generation | `<backup-root>/system/backups/<generation>/<kind>/<object-id>`, including the sealed recovery manifest |

Limit encoded key length to 1,024 bytes before reservation. Use deterministic
UTF-8 segment escaping. Reject traversal, separators inside segments, ambiguous
encoding and controls. Cap names at 255 UTF-8 bytes and keep their original display
values separately. A Trash key never embeds a live key or filename. Hold the series
lock during version reservation. Finalizing a changed file creates a new version and
swaps its logical link. Review, approval and capture references keep their exact
earlier versions and hashes.

## Upload, read and recovery

1. Reserve an upload intent with exact scope, key, version, length, SHA-256, purpose
   and expiration. Issue a presigned single PUT to that staging key after current
   quota and authority checks. An initial transfer grant lasts at most 5 min. Retain
   the reservation at most 24 h. A persisted or replayed receipt contains only the
   typed reference and outcome. Reauthorize reissuance. Once admitted, serialize
   attempts for a staging key. If the prior write or byte identity cannot be proved,
   quarantine it and create a new key for any authorized retry. Expired staging is
   retired only by exact locator after the cleanup fence proves no live commit,
   transfer deadline or reconciliation can still use it.
2. Commit claims the intent, verifies exact staged bytes and creates a server-only
   copy intent for the reserved immutable final key. Check source exact locator,
   length and SHA-256 and independently verify the final copy. Recheck authorization,
   references, expiry and revision in the transaction that exposes the finalized
   version. Any orphan stays unexposed and has an exact cleanup receipt. The
   repository must never overwrite an already published immutable key.
3. A metadata read returns safe availability. Before emitting a presigned GET, lock
   the object/ticket fence and reserve an exact-version hold. The edge admits a
   bounded full owner read or one canonical agent byte range of at most 8 MiB.
   Preserve offset, next offset, exact digest, EOF and the rest of the existing
   read envelope after adapting the byte transport. Require live scope to mint
   any fresh grant. Missing, staged, discarded and unverified versions grant no read.
   Repair needs fresh proof of the expected digest, size, authority and quota or
   a new approved version.

### Serving path

Require a dedicated object transfer edge behind Caddy. It is separate from the
Checklist API process. Clients reach Garage only through this path. Use SigV4 over
the exact configured HTTPS host, method, canonical path, required headers and
immutable locator, plus a server-bound grant with expiry and authorized byte limits.
Accept neither redirects nor a fallback to a less constrained operation. Before
issuing a grant, the API must know that the selected edge/backend profile has passed
the exact transfer tests for its deployment. Refuse an unsupported transfer.

Before forwarding a PUT, require one signed exact `Content-Length` and the allowed
checksum header if enforced by the backend. Refuse alternate length, compressed,
chunked or multipart client writes and unsigned method/header changes. Meter the
request body at the edge including an overflow/error path. Verify byte count and
digest at the edge even when Garage cannot enforce the checksum header. Success
requires the verified digest; a failed stream can leave only private staging.
For ranged GET require one signed `Range: bytes=start-end` with exact inclusive
bounds. Reject omitted, duplicate, compound, suffix or changed ranges. Verify 206,
matching `Content-Range` and length before forwarding headers/body. Fail closed if
a backend responds with a full object or unexpected transfer headers. Meter outgoing
bytes. Full reads separately bind exact length and version. Do not grant write,
list, delete, alternate verifiers or cross-origin use through this path.

A grant allows admission for at most 5 min. An admitted transfer has a hard 15 min deadline from
admission across both Caddy and the object edge. Enforce total time and abort both
directions at its deadline. An idle timeout by itself is insufficient. The read hold
starts before grant release and lasts through the latest possible admitted deadline
(issuance expiry plus 15 min and bounded clock uncertainty). Release early only with
durable proof that admission is closed and all admitted transfers ended. Restart
and lost-result handling keep the conservative deadline. Late byte delivery cannot
outlive it. Both hops check the current grant, issuer and grant generations,
active hold (for GET) and deadline at admission and immediately before each
bounded downstream send. Use the authoritative primary and the same authority
fence as issuer and project revocation. Start a bounded nonblocking handoff
under its shared lock. Keep network waits outside that lock. Revocation or a
failed recheck aborts both hops and discards pending chunks. Cap outstanding
queued bytes at 64 KiB aggregate per transfer, measured as plaintext across
both hops, including controllable HTTP, SDK, TLS and socket output buffers.
Partition that budget between the hops and use backpressure before queueing data.

Use one admission for both hops and both directions. Under the authority
fence and a deployment-wide capacity lock, the proxy counts durable live
`transfer_admissions` using one primary clock reading. A row counts while
`finished_at` is null and its absolute deadline has not passed. Charge the
grant's issuer ID across grant IDs and generations. Admit at most 32 in flight
and 2 per issuer, including replays. Reserve 64 KiB per admission, at most 2 MiB
of pending output across the deployment. Commit the reservation before opening
the upstream stream or allocating transfer buffers. Saturation returns 429
without queueing transfer bodies. The edge accepts only the exact internal
admission bound to the grant. Each admitted request is forwarded once. An
upstream retry or proxy restart cannot reuse that admission.
Use the bounded [transfer lane](cache.md#bounded-layers) for admission and
rechecks. Bound queued control work and prioritize rechecks of admitted streams.
Keep network waits outside the locks. Restart reconstructs the
capacity charge from the primary. Both hop endings release it early.
Otherwise hold it through the deadline, when both hops must have stopped.

Bytes already sent can arrive at the peer. This cap bounds the remaining
data handed off before a revocation. Deny a proxy path whose output queues or
per-send checks cannot be enforced. Require the Caddy transfer guard to cover
client-facing output, even when ordinary proxy buffering is disabled. Track
both hop endings for early hold release. A crash or missing end proof retains
the conservative hold deadline. Configure no-store at both origins. Track
transfer identity and end proof without collecting URI, filenames or capabilities.

Qualify through the actual Caddy/Garage path with exact lengths/checksums, missing
and alternate methods/headers, 200-response substitution for a ranged GET, replay,
delayed start, slow clients, expiry during transfer and cleanup during an active
read. After the first bytes, revoke the project grant and the issuer in separate
tests. Check both hops stop, failed authorization rechecks fail closed, the
client-facing proxy stays within the aggregate bound, and cleanup still sees
the hold until durable end proof or the deadline. Phase 1's loopback presigned
tests are evidence for the backend choice. Stall two transfers for one issuer
and reject another replay. Fill all 32 slots across issuers with stalled
clients and refuse additional admission before forwarding or allocating
transfer buffers. Check at most 2 MiB pending in aggregate, progress on
ordinary API calls and revocation, and capacity recovery only after both hop
endings or the hard deadline.

## Ticket closure and Trash

On Done or cancel set `retain_until = closed_at + closed_days` for eligible managed
ticket versions. Done still creates its evidence cleanup intent. Keep references,
holds, reviewed targets, shared ownership and the source archive, purge and external
file protections. Reopen or policy change recomputes eligibility under the ticket
fence. It cannot reverse a previously admitted irreversible effect. Keep logical
record purge and its own preview/retention separate from byte cleanup.

### Clear schedule

Capture current scope, filters, total count/bytes and the ordered versions, sizes,
dates, owners, policy/ticket/object revisions, state and reasons in one primary
snapshot. Store an immutable schedule (up to 20,000 entries, 30 min) ordered by the
captured due date with an ID tie. Refuse oversized requests with a narrower filter
option. Seal the schedule ID, ordinal, authority and scope into the cursor. Every
page projects the same frozen set and totals even after policy change. A scope,
generation or expiration change resets before any further disclosure.

The signed apply route binds schedule ID and digest to the reviewed selection.
An accepted apply pins those rows until its terminal per-item receipts. Any
automatic cleanup takes its own bounded scheduled set and has the same rechecks.
Under each removal fence compare exact versions, ticket and policy revisions,
current dates, holds and eligibility. Record removed, changed, newly held or skipped
against each reviewed item. Report actual removed sizes from those receipts.
Newly due versions cannot join an existing apply. Test policy edits between pages
and holds/reopen between preview and apply.

### Trash move

Commit an exact copy intent, copy to the protected Trash locator and verify its
length and digest. Before admitting live removal, recheck the stored copy identity
and protection, expected inventory, references, holds, job fence and a verified
backup-object proof from a published independent generation. Pin that exact backup
locator through reconciliation. The live and Trash locators are distinct and
immutable. After durable admission, only the exact removal intent may dispatch
or reconcile a delete. Reject a new read hold, check, lease or live reference to
that version. A reopen sees the in-flight state and retains it for reconciliation.
Record the Trash move complete only once absence of the live locator is proved and
the protected copy is still verified. Unknown outcomes keep both pins and reconcile
the same identities. No new deletion is inferred from a timeout.

Set a recoverable deadline 30 days from the durably completed move, even if the
copy was made weeks earlier. Protected Trash has no age-based lifecycle rule. Recheck
the exact locator before live removal, restoration and release. PostgreSQL admits
release only after the deadline and an under-lock check of restores and holds.
A protected copy remains available until its exact release or remains as a reported
repair case. Released copies use the lifecycle-only `trash/expire/` prefix. A
release worker can copy to that prefix before deleting its exact protected locator.
Partial release reconciles by locator, and a lifecycle worker can never expire a
protected or in-flight copy. Set the prefix lifecycle policy for `trash/expire/`
on the managed bucket when deploying Garage.
Record lifecycle timing separately from availability. A restore verifies bytes and
publishes a new immutable live version with fresh authority.

## Backup and migration

Each backup contains a full PostgreSQL dump, exact managed object copies and a
sealed manifest. Configure a private backup root for the recovery worker. On
Nalgrove it defaults to `/mnt/pool/backups/checklist` on the HDD pool, with the
database and live objects on SSD. Use an existing worker-owned directory with
mode 0700 on a verified mount. Recovery uses a verified snapshot and can lose
changes made after its capture. Continuous WAL archiving and off-box copies
are outside this policy.

The client export command publishes an immutable typed `portable_export` for the
exact backup ID, signed scope, format version and current incarnation. A dedicated
publisher builds its manifest and exact parts from the authorized portable
allowlist. Copy or serialize only allowlisted history and individually verified
portable bytes. If the backup has only a recovery image, refuse export until the
operator produces a verified portable projection through the restricted channel.
The client API and signer cannot fetch that image or its manifest to serve a request.
Publish the manifest and its ordered exact part list after independent digest
verification. Each portable read binds that manifest/digest and exact listed
bucket/key/version/size/digest to an owner grant and hold. Check type, scope,
manifest membership and locator at mint, replay and edge admission. The edge
retains the same bounded-send rechecks during transfer. Revoke or retire a
portable export through its own catalog and holds. Recovery images and their
sealed manifests are available only to the operator restore channel.

Capture acquires a durable removal barrier before taking the repeatable-read
snapshot. The barrier blocks new destructive admission and backup-proof retirement.
Under the same fence, drain and reconcile all previously admitted removals. If an
admitted effect remains unknown, either refuse capture or bind its exact required
object to a separately verified and pinned immutable locator before taking the
snapshot. A pin on an older generation by itself proves no new capture. A snapshot
may reference the pinned alternate only if the new generation copies and verifies
those exact bytes. The manifest records both identities. Do not capture from a
version whose last reachable locator can disappear.

Take the snapshot and record its exact inventory and pin required locators in
`backup_capture_locators` before narrowing any coarse barrier to those locators. Persist per-generation protection through copy,
independent hash/readback, DB snapshot digest checks and atomic manifest publication.
Resume or abort by durable barrier/intent state after restart. An explicit abort
retires the failed capture's protection only after no copy depends on it. Every
reference writer, check, read-hold admission and final removal uses the same
object/ticket fence and rechecks admitted intent under it.

Keep the newest `backup_keep_count` verified backups, ordered by capture time
descending then backup ID ascending. The setting defaults to 2 and has a minimum
of 1. Incomplete and unverified captures never occupy a slot. Restore holds,
owner pins, cleanup proof pins and pre-upgrade protection can retain extra
backups. A pre-upgrade backup stays protected until the upgrade has been verified
and its historical protection is explicitly released. Automatic pruning runs
after verified publication or a decrease in the count. Under the backup fence,
recheck restore holds, capture barriers and exact proof pins before admitting
a prune. Bind the count into the reviewed preview. A cleanup observation watermark carries no hold. Freeze the exact
retirement intent and mark the generation `retiring` in the same commit.
Exclude it from backup reads, restore and proof selection before any byte
removal. Reconcile the admitted file removals by exact locator across restart.
Remove the manifest after the managed copies and dump, then remove the empty
generation directory.
Once proved complete, clear the live locator and proof rows no longer pinned
and keep the generation as a `retired` tombstone with its original ordinal.
An unproved removal stays `retiring` for reconciliation. Retirement never
restores proof eligibility or reuses the ordinal.
Keep both job and page observations intact. Only a strictly newer verified
generation can rearm an eligible hold. Update the individual observation
under its receipt fence in the same transaction. A partial backup is never a
verified proof. Test either ordering of removal or capture admission, a check
racing cleanup, and crash between delete and receipt.

For managed imports, start from an owned verified directory descriptor. Open each
descendant by descriptor relative lookup with no-follow, directory/type and inode
checks. Reject symlinked ancestors, unsafe files, redirects and unapproved mounts
before file reads. Hash, verify and copy bytes from the same opened regular-file
descriptor. For an authorized captured link, read the link text using its verified
parent descriptor and never follow it. Preserve expected settled-missing state.
Keep external paths as inert pointers unless the authorized owning machine performs
a new exact capture. See [migration](migration.md#export-format-and-inputs).
