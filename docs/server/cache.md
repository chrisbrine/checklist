# Cache and memory

PostgreSQL and the OS own query/page caching. The Rust server holds no table mirrors.
Apply the architecture's limits to server RSS, including the allocator and mapped
runtime pages, with PostgreSQL, S3, reverse proxy and clients measured separately.

## Bounded layers

| Layer | Limit and admission |
|---|---|
| PostgreSQL | Start with `shared_buffers=256MB`, `work_mem=4MB`, `maintenance_work_mem=64MB` and a 2 GiB cgroup. Measure in phase 1. Count concurrent sort/hash operations and connections when sizing. |
| DB pool | 12 interactive connections, 4 background, 2 backup and 1 listener per server. Independent admission prevents a backup from starving claims and owner answers. |
| Decoded record cache | 24 MiB resident charge, at most 2,048 entries, 128 KiB charge per entry, 60 s TTL and LRU eviction. Key by server incarnation, project, family, ID and revision. Charge allocation capacities plus keys, indices and allocator allowance. |
| HTTP/API | Up to 64 concurrent ordinary requests, four 8 MiB admission slots for document commands, 1 MiB ordinary request ceiling, up to 256 KiB ordinary projection buffer per request. Large bounded projections stream from pages. SSE uses 64 streams and at most one 256 KiB page and one pending wake per stream. |
| Worker and S3 buffers | At most 4 concurrent internal object streams with 256 KiB chunks, 2 independent backup streams, and 4 long logical operations concurrently. The shared transient decode/encode arena budget is 48 MiB. Large history, descriptors and backups stream through it in bounded pages. |
| Client transfers | At most 32 in flight across the deployment and 2 per issuer. Charge 64 KiB per transfer across proxy and edge, for at most 2 MiB pending output. The transfer guard uses a separate, bounded admission and recheck lane with 2 DB connections. Leave the interactive and revocation path capacity available. |
| Proxy/client | No shared HTTP cache for app responses or file grants. App cache is in memory with an 8 MiB projection budget; Private owner credential files and bounded local draft journals stay separate from the cache. Rust CLI keeps only bounded replay/delivery context. |

Per-route lower limits remain in force. Cap decoded JSON depth at 64 for generic
payloads; route validators may use a lower limit. Require identity Content-Encoding for API/MCP. Reject compressed bodies before decoding.
Count the whole HTTP or JSON-RPC frame after transport framing removal and enforce the
wire limit during ingress. Enforce a separate decoded/expanded resource budget across
strings, object nodes, parser intermediates, nested payloads and serialization. Reject
an envelope or reassembly before allocation when its declared or accumulated size,
decoded charge, part count, order or digest exceeds [schema limits](schema.md#rows-and-constraints).
Acquire permits before allocating. Keep allocation charge until the final holder
drops it, including an evicted Arc still in a response, allocator capacity, copies
and queued output. A request body without a declared length reserves its frame
limit first. Its buffer doubles up to that reservation, the old buffer stays charged
while it moves, and after ingress the frame keeps its allocated capacity charged. LRU eviction does not release a reference's charge. When admission
cannot fit, bypass only if transient capacity fits, else apply backpressure. When a client falls behind,
return an explicit size/backpressure error or require reconnect. Never hold a
repeatable-read transaction open for a slow response. A protected receipt can be
stored as parts and reassembled inside the documented admission bound. The
server does not buffer a presigned upload/download.

## Invalidation and validation

Use the verified authoritative read/write primary for every authorization, cache
revision and projection read. In the same snapshot read authorization, revision,
incarnation, scope and cache fill or selected cached version. Cached
data is a decoded canonical record, before per-caller projection. Never cache auth
results, claim tokens, pending-owner filters, leases, SQL pages or object grants.
A write advances all affected revision heads and sends a post-commit wake.
The dedicated listener drains minimal durable identity/revision changes from its last
head. Evict superseded keys and retire derived views. On missing history, queue
overflow, listener disconnect or store-incarnation change, flush the cache and reset
the checkpoint. Cache timeout and delayed notices cannot serve an unauthorized
or old revision. Coalesce wakeups in one pending flag per listener or stream.

HTTP ETags bind identity, incarnation, authority epoch, revision and authorized
representation scope. Honor 304 only against that same authorized snapshot. Device clients keep the prior
authorized snapshot through reconnect and revalidate before using precondition
data. A store-incarnation change clears all cached remote projections. Swift
preserves local drafts under their original scope, with user confirmation required
for a rebind. [API](api.md) defines 304, SSE coverage and cursor reset.

### Database switch and recovery

The ticket detail route reads the ticket ID, ticket revision and joined status
revision in the authorization snapshot before asking the decoded-record cache for
that key. Related projections still run against that snapshot. The listener drains
at most 512 durable change identities per notification and flushes on a gap,
window change, disconnect or overflow. The operator metrics endpoint reports hits,
misses and current retained charge.

Pin the deployment's authorized primary identity. Verify server identity, primary
role and lineage with the production control plane, and reject unapproved endpoint
or primary changes even when SQL reports a writable connection. First deployment
has no automatic failover. On connection/identity discontinuity fence writes, reads,
worker dispatch and owner/agent authentication until recovery is verified. Reconnect
all pools and listeners, close streams, evict all cache and discard old checkpoints.

A later qualified switch can keep the incarnation only with the former primary
fenced and a durable continuity proof for every committed domain transaction,
receipt, revocation and external-effect admission, including commits whose replies
were lost. Also prove the candidate preserves the history and allocator/window
state through every externally published cursor watermark, including bootstrap,
ready and checkpoint cursors. Before publishing a cursor, durably record its
frontier outside the failed primary's sole failure domain or prove that the
candidate already durably has that frontier. Force a final commit frontier after
draining the fenced old primary, or use a prequalified durability guarantee
covering all commits through the loss and each transaction backing a publication
watermark. A sampled LSN, highest acknowledged receipt or candidate event head
alone cannot establish continuity. An unplanned loss without all-commit proof
uses explicit recovery. Same-incarnation failover stays disabled until this
protocol is implemented and qualified.

The recovery point is a verified full PostgreSQL dump and its paired object
copies. Their backup-filesystem artifacts and manifest are encrypted with
`age`. Verification and restore stream decryption and compare plaintext sizes
and SHA-256. A stream uses 64 KiB proof and encryption chunks. Header input is
limited to 4 KiB. Recovering from a backup can lose later commits. The backup policy
has no continuous WAL archive or off-box copy. See [backup and migration](objects.md#backup-and-migration).

Explicit operator recovery fences admission while reconciling effects and unknown
command outcomes. Rotate incarnation, the command admission MAC key and
authority/credential/cursor epochs. Use a fresh key outside the restored database.
Fence the former primary and every old issuing path before reopening. Establish
new device/session/grant authority before serving. Unknown provider effects
stay quarantined until reconciled under the original effect identity. Reopen
command execution only when every execution entry point, including adapters,
enforces [current command admission proof](api.md#command-identity-and-recovery).
If the old issuer cannot be fenced, the new key cannot be established or any
write entry point cannot enforce the proof, keep command admission and dispatch
fenced. The new issuer mints new IDs only. Even when the original receipt and
reservation are both missing, re-enrollment cannot validate a pre-recovery ID.
Do not retry an unresolved intent with a fresh ID.

An authorized old cursor resets, and an old ETag at a reused origin receives a
fresh 200 even at the same numeric revision. Test missed notifications, revoked
grants on a stale candidate, and conditional reads across recovery. In the
switch test, commit an edit, lose its HTTP reply, publish its cursor to a
second client and offer a candidate missing the commit and UUID reservation.
Refuse same-incarnation admission. After explicit recovery and re-enrollment,
check cursor reset and refusal of the old ID with its old proof, with no proof
and with a proof for a different UUID. Verify that an independently new intent
executes once with a new admission.

## Qualify memory and reads

Use a signed or release-optimized build. An idle steady state and the ten-minute
loaded steady window must stay below **256 MiB** for the server PID. A cold startup,
burst, backup, retention reconciliation or restore-preview peak must stay below
**768 MiB**. Define loaded steady as the max of sampled RSS after a 2 min warmup
for the repeated interactive workload. Define peak as the larger of process high-water
and sampled RSS when available. Log the method and units. Restart and repeat worst
case after fixing a memory regression. Take PostgreSQL and object-store maxima
separately.

On Linux sample `VmRSS` and `VmHWM` in `/proc/<pid>/status` every 200 ms. Record
cgroup v2 `memory.current`, `memory.peak` and process private/PSS from `smaps_rollup`
when allowed. Use jemalloc allocated/active/resident counters to identify fragmentation.
On macOS sample `ps -o rss= -p <pid>` every 200 ms and capture process footprint and
peak resident usage from `footprint` and the sampler's `getrusage` when launching the
process. Report sampled RSS and physical footprint separately. Sample allocator and cache
charges alongside database latency/retries. Record the host, build, run bounds, corpus
sizes, architecture and allocator, including the behavior after disconnect, output queue
backpressure and reconnection. Exercise compressed and over-framed ingress refusal,
oversized aggregate parts, eviction with concurrent slow consumers and output
backpressure. Measure actual proxy and SDK buffering, including revocation with
client-facing queued bytes, and verify absolute object-transfer deadlines through
the deployed route. Set the peak gate from RSS/peak on both OSes, and report
footprint separately on macOS.

Run empty correctness, 20,000 tickets/500,000 events and a rehearsal-sized owned backup
copy with descriptor-heavy jobs and protected large receipts. Include ticket, inbox and
workspace pages; repeated claim/review revisions; one full backup plus file verification;
retention load and an SSE client that cannot keep up. Compare startup, cache hit ratio,
pool waits and `EXPLAIN (ANALYZE, BUFFERS)`. Measure p95 request time and cold first
meaningful content against the existing 200 ms and 2 s local targets.
Record output and retained size separately. Size is testable even before the full
synthetic quality run. No production memory result is implied by these ceilings.
