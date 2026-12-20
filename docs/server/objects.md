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
   an authorized retry needs a new staging key. Expired staging is
   retired only by exact locator after the cleanup fence proves no live commit,
   transfer deadline or reconciliation can still use it.

   Before checking quota, look for managed reservations at least five minutes old
   whose grants have all expired. Every admitted PUT must have a `finished_at`
   at least one hour before the check. That timestamp covers the edge and proxy
   end times. Garage can queue an asynchronous object insert before replying to
   a PUT. An immediate HEAD after the edge closes can miss that insert. The
   one-hour wait gives the insert time to become visible. A trusted HEAD must
   confirm the exact staging key is absent. Present keys and inconclusive
   lookups keep their charge. After command admission and authority checks pass,
   recheck under the object lock and exclude queued or running commits and
   claimed copies. Mark the upload and object expired and keep their history.
   The project limit is 32 pending uploads and 4 GiB. A quota refusal gives
   `UPLOAD_QUOTA_EXCEEDED` with `pending_uploads`, `pending_bytes`, `limit_bytes`
   and `requested_bytes`.

   When quota blocks a fresh machine source capture, check the latest eligible reservation
   for the same ticket, issuer authority, name, size and digest. Check only an
   admitted staging key whose transfer ended or reached its deadline. When a
   trusted HEAD finds the key, recheck the reservation under the project quota
   and object locks and return the existing upload for ordinary commit. A
   missing key can free quota only through the one-hour expiry check above.
2. Commit claims the intent, verifies exact staged bytes and creates a server-only
   copy intent for the reserved immutable final key. Check source exact locator,
   length and SHA-256 and independently verify the final copy. Recheck authorization,
   references, expiry and revision in the transaction that exposes the finalized
   version. Any orphan stays unexposed and has an exact cleanup receipt. The
   repository must never overwrite an already published immutable key.
   For `project_icon`, the staging proof covers the original still PNG, JPEG or
   WebP (up to 5 MiB and 2,048 pixels per edge). Fit the image to a metadata-free
   PNG with a 256-pixel maximum edge. Persist the normalized proof with the
   one-shot dispatch fence and verify the final PNG before publication. The
   upload receipt and project icon retain that normalized SHA-256. Recovery of
   a dispatched upload reads only the final key with its saved proof.
3. A metadata read returns safe availability. Before emitting a presigned GET, lock
   the object/ticket fence and reserve an exact-version hold. The edge admits a
   bounded full owner read or one canonical agent byte range of at most 8 MiB.
   Preserve offset, next offset, exact digest, EOF and the rest of the existing
   read envelope after adapting the byte transport. Require live scope to mint
   any fresh grant. Missing, staged, discarded and unverified versions grant no read.
   Each lease names the actual `representation` (`original` or `preview`) and
   exact `object_version`. A preview request may serve the original with its label.
   Supplying `object_version` selects the exact retained bytes linked to the scoped
   attachment, including an older version still available after the head changes.
   A lease that selected the current head keeps any already-issued exact transfer
   when the head moves. A new grant for that earlier version requires the explicit
   version selector.
   Repair needs fresh proof of the expected digest, size, authority and quota or
   a new approved version.

For a machine source capture, the `source_capture` object is one immutable
archive. It starts with `checklist-source/1\n`, then the regular file bytes
in path order, a UTF-8 JCS catalog, and an 8-byte big-endian catalog length.
The catalog records offsets from the start of the archive, file lengths,
executable bits, SHA-256 values, deleted tracked paths and literal link targets
with hashes. It also records the
base commit, raw index SHA-256 and explicitly included paths. Links and
deletions carry no file body. A tracked file replaced by a directory is
deleted and its new child entries are captured. A tracked child under a new
regular file is deleted and the replacement file is captured. Reviewers can read the length from the last
eight bytes and retrieve the catalog and file bodies with exact-version
attachment ranges.

Reserve a new series with the archive length and SHA-256. Use the ordinary
staging verification, immutable copy and publication checks. Register only
the upload published by the same agent, grant and ticket revision. Registration
creates the ticket attachment that selects the exact archive through the same
read holds as other managed originals. This uses ordinary ticket retention.
Both the archive digest and source catalog digest survive in the review target.
Submit and review take a short exact-version reader hold under the ticket and
object fences, then verify the backend stream outside the database transaction.
The workflow rechecks the held locator and availability before accepting the target.
Each capture is bounded by the `source_capture` object limit of 1 GiB and 50,000 paths. Every other object kind keeps 500 MiB (project icons 5 MiB).

When the edge returns an unsuccessful PUT status, the broker reports
`ASSET_UPLOAD_REFUSED` or `SOURCE_UPLOAD_REFUSED` with the HTTP status. After a
successful PUT, the broker retries `OBJECT_TRANSFER_IN_FLIGHT` on attachment
and source publication with the original command ID and admission proof.
Retries stop before the broker deadline. If the transfer is still in flight,
the broker returns the code, command ID and unknown outcome. In the same
broker, replay with the original arguments and the returned command ID in
`_meta["checklist/command-id"]` to reuse the uploaded data. The code is never
permanent: it lasts at most until the upload's admission deadline (60 s plus
1 s per 64 KiB, at most 15 min). A replay after that deadline publishes the
verified bytes or returns a terminal error such as `SOURCE_CHANGED` or
`OBJECT_UNAVAILABLE`; after a terminal error, upload again with a new command ID.

### Serving path

Require a dedicated object transfer edge behind Caddy. It is separate from the
Checklist API process. Clients reach Garage only through this path. Use SigV4 over
the exact configured HTTPS host, method, canonical path, required headers and
immutable locator, plus a server-bound grant with expiry and authorized byte limits.
Accept neither redirects nor a fallback to a less constrained operation. Before
issuing a grant, the API must know that the selected edge/backend profile has passed
the exact transfer tests for its deployment. Refuse an unsupported transfer.

In the CL-552 Nalgrove profile the existing transfer authority is
`checklist-objects.nalgrove.home.arpa:9443`. The gateway reaches it through
the fixed, [firewall-qualified host path](web-client.md#gateway-to-object-ingress).
Browser reads use same-origin attachment, media-original and project-icon
routes on `checklist-web.nalgrove.home.arpa`. The typed `browser_reader`
authority branch in the transfer edge and SQL binds each GET grant to the exact
family, project grant, object version/digest and hold. M4 requested-file PUT
uses its separately signed credential and upload binding. Both use the strict
port-9443 guard and edge defined here. Stock Caddy at the browser origin has an
additional measured residual output window after gateway cancellation.
[Browser transfer authority](web-client.md#browser-transfer-authority)
· [Requested-file uploads](web-client.md#requested-files)

All three browser read hold types use the private `POST /v1/web/media/release`.
Its release-only verifier binds the recorded issuer, project and hold. The
handler reuses `close_reader` and returns `admissions_closed` and
`retention_active` separately. Closing a gateway task or Caddy client connection
does not end retention. Require durable end evidence for every admitted hop or
keep the conservative deadline. M3 cannot obtain a durable stock-Caddy
browser-tail end receipt, so admitted browser delivery retains its hold through
that deadline. `media_example_read_release` remains the native owner route.
[Unified browser release](web-client.md#unified-browser-media-release)

The trusted launcher supplies the current composed profile SHA-256 in
`CHECKLIST_SERVER_TRANSFER_PROFILE_SHA256` and the absolute receipt path in
`CHECKLIST_SERVER_TRANSFER_QUALIFICATION_FILE`. The profile digest covers the
selected Caddy guard, transfer edge and Garage builds and effective settings.
Only the deployment controller may write the receipt or its parent directories.
After qualifying that exact profile, the controller provisions a root-owned JSON
receipt of at most 4 KiB with `schema: "checklist-transfer-qualification/1"`,
`outcome: "passed"`, and the exact `profile_sha256`, `transfer_origin`,
`server_id`, `store_incarnation`, `s3_endpoint`, `s3_region`, `s3_bucket`, and
`s3_export_bucket`. The server checks these against its startup configuration and
verified store identity. Missing or mismatched evidence disables grant signing and
transfer discovery. Close the serving profile before changing a measured component
and restart with evidence for its replacement.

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

The edge accepts the app's optional `Cache-Control: no-store`,
`Accept-Encoding: identity`, `Accept`, `Accept-Language`, `User-Agent` and
`Connection: keep-alive` or `close`. It consumes that metadata at ingress and
sets its own cache and connection policy on the forwarded request. The input
header allowlist stays closed. Required signed fields occur exactly once and must
match the grant.

A grant allows admission for at most 5 min. An admitted transfer has a hard deadline from
admission across both Caddy and the object edge. A download has 15 min. An upload has
60 s plus 1 s per 64 KiB of the grant's size, at most 15 min (CL-618, CL-625): a 64 KiB
report gets 61 s, a 1 MiB file 76 s, a 15 MiB file 300 s, and a file of 52 MiB or more
the full 15 min. CL-625 measured 910 completed live uploads: the slowest took 42.5 s
(740 MiB), the slowest sustained rate was 801 KiB/s (24 MiB) and the slowest small upload
took 10.9 s. The slowest transfer path seen, an 8 MiB container download, ran at
193 KiB/s. The 64 KiB/s floor is 12 times below the slowest upload rate and 3 times below
that path, and the 60 s base is 5.5 times the slowest small upload. Enforce total time and abort both directions at its
deadline. A commit returns `OBJECT_TRANSFER_IN_FLIGHT` only while an admission for the
upload is unfinished and before this deadline. An aborted or stalled upload therefore
blocks its commit for at most that time, even when the edge could not record the end
of the transfer. An idle timeout by itself is insufficient. The read hold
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

For PUT body data, the edge may keep one current primary check under the same
shared locks across immediately ready, bounded writes. Each write stays inside
the socket output limit and the admission deadline. The write loop stops on
backpressure or after 1 ms or 256 KiB, whichever comes first. It releases the
fence before waiting on either socket. The shared locks prevent a revocation
from committing during the loop. The edge starts zero new writes after the
revocation commits. Bytes already handed to the socket remain subject to the
64 KiB aggregate bound. The final PUT bytes still require a fresh primary check
after length and digest validation.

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
If the initial PUT admission insert times out on a primary lock and its
rollback succeeds, retry once within the same preflight deadline. Release the
admission lane during the pause. Check the grant, reservations and capacity
again before any bytes are forwarded. An uncertain commit ends the attempt.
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

## Media intake and terminal warnings

Selected PNG and JPEG originals must decode before media intake classifies them
as images. Intake caps the input at 16 MiB and the aggregate decoded canvas at
16 million pixels. The process holds one inspection permit through decoding.
The `zune-image` 0.5.0 build enables only JPEG and PNG. `zune-core` 0.5.4 supplies
the strict-mode, checksum and allocation options. [Decoder features](https://docs.rs/crate/zune-image/0.5.0/features)

The ticket transition commits a terminal trigger with its link cutoff and its
pre-exit receiving fence. The regular worker resumes from a durable cursor and
checks linked rounds, named tickets and published manifest members in pages.
The trigger cutoff preserves recipient ticket links across later edits. Each
recipient page dispatches at most eight warnings. The notes, warning receipts
and next cursor commit together. A stale receiving grant saves the note for
pickup. A purged recipient ticket gets no new note.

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
A purged ticket with `status_id IS NULL` still counts as closed whenever
`closed_at IS NOT NULL`, so clear schedules, automatic candidate selection and
per-item worker rechecks treat it identically (live purges clear `closed_at`
and handle bytes via their own deletion job).
Under each removal fence compare exact versions, ticket and policy revisions,
current dates, holds and eligibility. Record removed, changed, newly held or skipped
against each reviewed item. Report actual removed sizes from those receipts.
Newly due versions cannot join an existing apply. Test policy edits between pages
and holds/reopen between preview and apply.

For an owner apply, the worker checks the exact device and project grant
generations from the reviewed scope before creating a copy intent and again
before admitting removal. The authority rows remain locked through admission.
After a grant change, new effects are skipped. An already admitted removal
reconciles against its durable intent. Automatic work uses its service scope.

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

Project import staging uses a shared project-scoped `project_import` upload. A
worker reservation requires a writable workspace and the current `import_preview`
capability. Commit applies the ordinary upload commit admission. The import
worker reads only an available, verified upload for the original project, issuer,
issuer generation, grant generation, incarnation and authority epoch. Inputs supply
an opaque upload ID.

Each backup contains a full PostgreSQL dump, exact managed object copies and a
sealed manifest. Every artifact stored in the backup root uses streaming binary
`age` encryption to the X25519 recipient derived from the worker's identity file.
Verify encrypted artifacts by decrypting them and matching their recorded plaintext
length and SHA-256 before publishing them. Interrupted staging files also contain
ciphertext. The worker pipes `pg_dump` into its age writer and streams managed
objects directly to encrypted recovery files. Its operation scratch holds an
encrypted dump and manifest for restart. The worker retires those files and
their partials before recording either terminal outcome. Restore verifies and
decrypts into private recovery staging. Plaintext or unauthenticated artifacts
fail verification. The worker matches the restored catalog's managed IDs,
locators, sizes and digests to the authenticated manifest before completing
the original restore operation.
Give the recovery worker a private backup root and a mode-0600 X25519 identity file. On
Nalgrove it defaults to `/mnt/pool/backups/checklist` on the HDD pool, with the
database and live objects on SSD. Fleet checks the Btrfs UUID on the open, private
directory and passes it as fd 3. The descriptor worker retains that handle. It
opens, creates, renames and removes descendants relative to directory handles and
refuses symlinks and mount crossings. Recovery uses a verified snapshot and can lose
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

The private publisher reads a typed newline-delimited projection from
`work_dir/projections/<backup UUID>/<lowercase hex SHA-256 of project ID>`. The
operator supplies the projection from an isolated snapshot. From the restricted
server binary, invoke `move-import register-projection --operator-config PROFILE
--backup-id BACKUP_UUID --manifest-sha256 DIGEST --project PROJECT --work-dir WORK_DIR`.
The profile pins the executable, installation and incarnation. Use private
parent directories and a regular private spool file. The registration binds
the canonical typed bytes to the exact verified recovery manifest and captured
project. The publisher rechecks the projection digest and current grant before
publishing parts. Paths and unfiltered source content stay in the private worker.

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

### Managed text reports

The [native report selector](../mcp-contract.md#managed-report-text) supplies
a bounded in-memory body from the checking session. It needs the same verified
channel as a workspace upload. The broker hashes the exact bytes, checks the
supplied digest, reserves the ticket upload and transfers that same body.
The replay cache keeps the intent digest and staged arguments. It grants no
directory access. Private scratch paths remain outside workspace staging.

### Local file staging

For managed imports, start from an owned verified directory descriptor. Open each
descendant by descriptor relative lookup with no-follow, directory/type and inode
checks. Reject symlinked ancestors, unsafe files, redirects and unapproved mounts
before file reads. Hash, verify and copy bytes from the same opened regular-file
descriptor. For an authorized captured link, read the link text using its verified
parent descriptor and never follow it. Preserve expected settled-missing state.
The macOS and Linux brokers use the same local-path staging flow for
`attachment_add` and `project_icon_import`. Each opens under the pinned enrolled
workspace, checks file type and length, then stages the exact bytes as the
workload identity. The broker rechecks the current binding before sending
bytes and before forwarding the staged command. Keep external paths as inert
pointers unless the authorized owning machine performs a new exact capture. See [migration](migration.md#export-format-and-inputs).
