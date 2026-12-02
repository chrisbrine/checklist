# HTTPS and MCP API

The contract version is v1. Request and result field names retain the current reachable
Swift schemas in [the MCP contract](../mcp-contract.md) and [prepared schemas](../../contracts/README.md).
Use the installed source catalog as the baseline when an older prose row proposes a different
name. Port each tool's closed schema, description, annotations, conditional fields and known
errors with its domain group. The route manifest below is exhaustive for the source catalog
and shim, including gated and retired methods. Documented representations and aliases are
called out. A role sees only its enabled tools; absence from a catalog grants no call bypass.

## HTTP resources

Routes use their specified authentication. Liveness is public. Ready and metrics are
operator surfaces. Pairing challenges use their one-use enrollment credentials. A verified
host setup handshake can read limited service information and obtain setup capability before
project enrollment. Use `Content-Type: application/json`, UTF-8, UTC RFC 3339 times, and
lowercase rendering for new UUIDs. Keep historical opaque IDs stable. Resolve ticket keys only
inside the requested project. A ticket path accepts exactly one ticket ID or display key.
HTTP query arguments use field names directly for scalar values. Use repeated parameters
for arrays of scalars. For compound fields only, encode the JSON object in `filter` as
unpadded base64url of its canonical UTF-8. Reject duplicate scalar fields, unknown fields,
a mismatch between path and query/body, and URLs over 16 KiB. A POST query listed below is
used when a typed request needs a body, a lease or admission to durable work.

| HTTP surface | Class | Access and result |
|---|---|---|
| `GET /health/live`, `GET /healthz` | Client | Process liveness. |
| `GET /health/ready`, `GET /readyz`, `GET /metrics` | Operator | Dependency readiness and private metrics. |
| `GET /v1/projects/{project_id}/tickets/{task_ref}` | Client | A scoped resource. The manifest lists other typed resources. |
| `GET /v1/queries/{name}`, `POST /v1/commands/{name}` | Manifest | These are route families. Forward only concrete names assigned a class by the manifest. |
| `POST /v1/command-admissions` | Client | Mint a new command UUID and its admission proof for an authenticated logical principal. Empty request body. |
| `GET /v1/commands/{command_id}`, `GET /v1/operations/{operation_id}` | Client | The issued principal's scoped command and durable operation. Command paths require a valid command UUID. |
| `GET /v1/operations/{operation_id}/wait` | Client | Same terminal result or present state with `wait.finished=false`. It starts no new operation. Requires same principal and original scope. |
| `GET /v1/projects/{project_id}/objects/clear-schedule`, `POST /v1/projects/{project_id}/objects/clear-schedule/{schedule_id}/apply` | Client | Read an immutable schedule by ordinal. Apply the reviewed identity with a signed owner command. See [objects](objects.md#ticket-closure-and-trash). |
| `POST /v1/projects/{project_id}/uploads`, `POST /v1/projects/{project_id}/uploads/{upload_id}/commit` | Client | Authorize and finalize exact staged bytes. A commit can return an operation. Leased downloads come from the resource's read command. |
| `GET /v1/backups/{backup_id}`, `POST /v1/backups/{backup_id}/export` | Client | Scoped receipt or signed owner's portable manifest and exact-version handles. Recovery artifacts are restore-channel only. |
| `POST /v1/host/observations`, `POST /v1/host/deliveries/lease`, `POST /v1/host/deliveries/{delivery_id}/result` | Client | Machine-only native evidence, bounded lease and exact fenced result. The [T3 adapter](#t3-code-host-adapter) reuses these routes. |
| `GET /v1/events`, `POST /mcp` | Client | Application SSE and MCP Streamable HTTP, respectively. |
| `GET /mcp`, `DELETE /mcp` | Client, legacy MCP only | Enabled and negotiated compatibility profile with valid session headers and current enrolled authority. |

Strong ETags include the decimal revision and an opaque digest of installation ID, store
incarnation, authority epoch, issuer/scope and generation, representation parameters and
the representation bytes or an invariant that uniquely determines them. Authenticate
and evaluate authorization, revision, representation and tag in the same primary DB
snapshot. A legacy numeric tag is a miss. Same-revision resources across recovery or
different authorized representations cannot return 304. The response includes the
current revision for existing write preconditions. A 304 preserves the covered snapshot.

Require `Cache-Control: no-store` on every response with a live capability, claim token,
challenge, credential, authorized file URL or cursor. Other scoped reads may use
`private, no-cache`. Capability-bearing responses and their redirects never undergo
conditional reuse. A successful command or status read may project a fresh handle with
current authorization. The durable receipt contains only a typed reference and outcome.

HTTP mutations use the current scope-bound ETag in `If-Match` or the unchanged
`expected_revision` JSON field when the command requires a revision. Validate the tag's
scope and current representation under the write fence. If both appear, require the
tag's revision to equal the body revision. Multi-resource
writes carry their complete expected revision maps (and direction cursors) in JSON. No wildcard.
Refuse an absent required precondition with HTTP 428; refuse stale state with HTTP 412 and
`REVISION_CONFLICT`. Include only the current revision and scoped reconciliation details safe
for that caller. Never overwrite a client's stale draft.

### Deployment route set

Generate the client Caddy allowlist from only the **Client** method/path pairs in the
resource table, auth list and manifest. A placeholder is one validated path segment.
The **Manifest** aliases above generate no entries. **Operator** HTTP paths are
served on the internal listener. **Shim private** paths are served only on the
private host ingress. The exported route registry must reject conflicting class
assignments for an exact pair. Keep the auth checks on each forwarded pair, including
the legacy MCP condition. A prefix glob grants no forwarding. Each auth path below
has class **Client** and allows only POST.

- `/v1/auth/owner/pair/challenge`, `/v1/auth/owner/pair/finish`, `/v1/auth/owner/challenges`, `/v1/auth/owner/enrollments`
- `/v1/auth/machines/enrollments`, `/v1/auth/machines/pair/challenge`, `/v1/auth/machines/pair`
- `/v1/auth/agents/challenge`, `/v1/auth/agents/enroll`
- `/v1/auth/token/challenge`, `/v1/auth/token/refresh`
- `/v1/auth/issuers/{id}/revoke`, `/v1/auth/issuers/{id}/key-approvals`, `/v1/auth/project-grants/{project_id}/{issuer_id}/revoke`

Device or machine rotation and additional-device approval use the same typed
pair/approval commands and exact approved key/purpose. Offline recovery stays on
the restricted admin socket (class **Operator**, no HTTP forward). See the
[deployment boundary](architecture.md#network-route-and-log-boundary) for the private
shim ingress, operator listener and transfer origin.

## Errors and command receipts

Direct HTTP success has `{"data":{...}}` and, for a command, `command_id` and
`command_outcome`. Return 200 for ordinary terminal success and 202 with
`command_outcome:"accepted"`, `operation_id` and `Location` for durable admission.
A success with delivery errors keeps its success and honest delivery results. Preserve
the current optional `_checklist` status, owner-answer, pending-note and maintenance
observations with their existing visibility and delivery semantics. Such observations
alone never establish that a command committed or that a recipient acknowledged it. Refusals use
`{"error":{"code":"CODE","message":"...","details":{...}},"request_id":"..."}` plus the
command ID/outcome when known. Preserve the existing distinctions and reason codes.
Use 400 invalid input, 401 absent/expired auth, 403 insufficient grant or owner channel,
404 absent/hidden resource, 409 domain conflict, 410 retired receipt, 412 revision conflict,
413 body/output too large, 429 backpressure and 503 dependency/maintenance unavailability.
Unknown outcomes carry the original command ID. Use `Retry-After` for a timed refusal when
known. A caller reconciles `unknown` with the original receipt.

### Command identity and recovery

For a new intent, call `POST /v1/command-admissions`. Return
`{"command_id":"<uuid-v4>","command_admission":"<opaque proof>"}` with
`Cache-Control: no-store`. The server generates the UUID. The mint route accepts
no caller-selected UUID and creates no command or reservation. Require current
authentication and writable mode. Limit proof values to 512 ASCII bytes.
Authenticate a versioned tuple of server ID, current incarnation, stable logical
principal and generated UUID with HMAC-SHA-256 and a purpose-specific key for
the incarnation. The proof carries no command authority. Keep it out of logs,
events, durable replies and exports.
The compatibility surface accepts every UUID Swift accepts with `UUID(uuidString:)`
for historical lookup and replay. Preserve the exact Swift ID string and reserve
its parsed UUID so a case variant cannot bypass cutover protection. Idempotency
uses the stable logical principal and command ID.
Compute SHA-256 over RFC 8785 canonical JSON of `{method,project_id,args}` after
path/scope normalization. Include logical preconditions. Exclude command ID, credentials
and transport headers. A different digest yields `IDEMPOTENCY_CONFLICT`.

Before any execution-capable admission using a command UUID, require a current
proof for that exact UUID and principal under the admission fence. This applies
to synchronous, queued, typed-resource and tool mutations, including owner
commands and any setup command that can execute with a UUID. Mint for the
authenticated setup principal where that setup call is allowed. Clients and
adapters that submit writes store the ID and proof with the intent
before first send. HTTP supplies `Checklist-Command-Admission`. MCP supplies
UUIDs use the existing HTTP `command_id` field where defined and
`Checklist-Command-Id` otherwise. MCP supplies
`params._meta["checklist/command-admission"]` on `tools/call`, with the UUID
in the existing command arguments where supported or in
`params._meta["checklist/command-id"]` otherwise. If both ID fields are present
their parsed UUIDs must agree. Forward the original ID and proof unchanged on
first send and retries. Never mint a replacement for a pending intent.

An authorized lookup or digest-matched terminal replay can use a retained
receipt without the original proof. Normal current authorization, receipt
expiry and legacy reservation checks still apply. For an unrecognized ID or
execution-capable replay, missing, invalid and old proofs return HTTP 409 or
the MCP tool error `COMMAND_ADMISSION_REQUIRED`. A supplied ID without a proved
outcome returns with `command_outcome:"unknown"`; a request with no ID reports
the missing admission without an outcome. Reserve no ID and perform no write
or dispatch on this refusal. A client without mint support can read and recover
authorized retained terminal results. See [database recovery](cache.md#database-switch-and-recovery)
for the reopening gate.

Atomically reserve command, intent and operation on long-command admission. Pre-admission
refusal reserves nothing. An operation moves queued → running → succeeded or failed.
A completed semantic commit and its receipt win over a missing worker acknowledgment.
Success points at the canonical command receipt. A private failure uses a separate
canonical error slot. Bind any real slot and its original project or store removal
scope at first write. Retain the binding through readmission, restart, success and
import, even when the error mentions no ticket. A restart or restore can record
a typed current `OPERATION_INTERRUPTED` or `OPERATION_RESTORED` with its own replay
deadline and no private slot. Derive the existing method-specific message, original
command ID, reason and unknown or rejected outcome from the typed state. This is
the current error even if an older private slot exists. Purge still selects and
retires that private slot using its original scope. Queueing and success clear
the typed projection and deadline. After success expose only the success projection.
A definite failure is terminal subject to proven backup reconciliation below.
An interruption in this incarnation or a bounded `BATCH_REVIEW_RETRY`
can leave an explicitly recoverable failure. Keep the prior unknown-outcome bit across
failed → queued → running and across another restart. Queued at interruption is rejected
only if no earlier execution was uncertain. An incarnation change disables recovery.
The first terminal `media_round_delete` outcome stays final even if uncertain. A
terminal `backup_create` never readmits work. At startup, examine failed backup
metadata as well as queued/running rows. On move, reconcile within the verified
source snapshot before rotation. Correct a failed backup state to succeeded only
from an already committed semantic receipt with the exact principal, original
command ID, method, scope and intent digests. The receipt and operation must
both match the enclosing incarnation. Use the active installation at startup
and the verified captured source at move before rotating authority.
Keep the operation ID, canonical result and existing expiry. An expired semantic
receipt stays expired. Keep the first terminal error unchanged if the proof is
absent or mismatched. Redispatch neither case. Read domain storage receipts
separately to reconcile byte jobs.

Only identical original-ID replay can readmit a recoverable operation. Recheck current
authority, exact digest, same incarnation and original scope. Under the
receipt/operation fence check that the current error projection is readable.
For a typed interruption use its own deadline and retirement state independently
of any superseded slot. Otherwise require the canonical private error receipt.
Look for a prior semantic commit before resetting to queued. Retain the original
operation ID and any private slot, including a retired one.
Other duplicate admissions return the prior operation acknowledgment/result. Status
and wait observe only. Claim-producing terminal results can project a new claim token
only after current attempt, binding and revocation checks. Report the original envelope
(including failure) from compatibility wait. Accept zero and fractional seconds,
default 45 s, clamp above 45 as in the Swift shim, and require the original project
when scoped. A timeout returns `wait.finished=false`; disconnect or wait never
cancels, restarts or acknowledges work.

Keep inspectable success and failure receipts for at least 30 days from their terminal
time, subject to source removal and protected references. An expired body always
yields `COMMAND_RESULT_EXPIRED` from `command_status`, `operation_get` and
`operation_wait`, including canonical error bodies. Retain the digest tombstone for
the store lifetime. An expired failure cannot readmit work. The transaction that
publishes a result or selected-file preview obeys the [removal fence](schema.md#removal-fences).

### Migrated principals

Preserve the Swift namespace `installation + ':' + (sessionID ?? role)` as historical
identity. A live owner or a rebound native worker can look up that namespace only
through a verified continuity binding for the exact source snapshot and logical caller.
Search eligible legacy reservations before accepting a new execution in that
principal's namespace. Verify the exact method-specific Swift digest and current grant
before replaying a result. When the digest cannot be reproduced, an authorized
`command_status` may return redacted historical status; mutation replay refuses.
An ambiguous or unproved binding gets no receipt disclosure, and an imported
reserved UUID cannot be admitted as that caller's fresh intent. Return a generic
command-ID refusal on submission and scoped not-found for unauthorized status.
Fresh IDs retain ordinary per-principal idempotency. See [migration](migration.md#stage-and-verify).

### Durable result and event fields

Use an explicit allowlist for each versioned method and record family, including
nested bodies and payload parts. Ordinary receipts allow typed business fields and
safe outcomes only. Upload stores upload ID, target, declared digest/length, binding,
deadline and state. Read stores exact object/version, allowed range, scope binding,
deadline and outcome. Export stores manifest identity, scope, deadline and outcome.
Claim receipts store attempt and binding references. Auth receipts store issuance
metadata and keyed verifiers in auth tables. Operation intents store safe typed
arguments or staged file IDs, and failure receipts store scoped codes and allowlisted
details. The owner-signed backup export command returns a typed `portable_export`
ID, its allowlisted portable manifest identity/digest and authorized handles for
that manifest's exact parts. Sign the exact backup ID, export scope and format
version. On replay, reauthorize the owner and scope before returning an eligible
handle for the original portable manifest and exact locator. The mint and edge
both require a published `portable_export` and exact membership in that manifest.
Operator generation IDs and recovery locators confer no client read authority.
See [backup and export storage](objects.md#backup-and-migration).
Events store actor, type, revisions, stable references and specifically
allowed history fields. Unknown variants are rejected or reduced to redacted historical
status on import. Never store bearer material, one-time secrets, claim tokens, signed
URLs, reusable callbacks, raw host credentials or reusable staging handles in journals,
events, payload parts, portable exports or logs. An upload, read, claim or export replay
reissues only an eligible current capability bound to the original scope and exact
resource. Otherwise return the safe result without a handle. Encrypted operator
recovery images have their own [backup boundary](migration.md#export-format-and-inputs).

## Pagination and application event stream

New generic collection defaults are 50 and 200 (default and maximum). Inherited reads use their own limits. Use keyset order with a unique stable ID tie-breaker, e.g. `(created_at,id)`.
Normal pages use one transaction snapshot and include `items,has_more,next_cursor`
and scoped counts only where the source projection promises them. Encode cursor version,
query shape, sort boundary, coverage, issuer, grant scope and generation, store incarnation
and mint time inside an AES-256-GCM authenticated encrypted token. Use a fresh 96-bit
random nonce, cursor-purpose and key-version authenticated data, and base64url transport. Do not return internal event
sequences or a global high-water mark in any surface. The cursor lifetime is 24 hours.
Refuse expiry, tampering, changed query/scope/generation, lost window or invalidated
projection with `CURSOR_RESET`; include the reset reason, not the old scope. The caller
reloads the first page after reset. Preserve stable snapshot semantics for media and edit
plans that promise frozen membership. Persist only bounded ordered refs/observed revisions
in an expiring query snapshot for these routes. Compare each selected ref to its current
revision on write. Snapshots have no authority. An overlarge scan returns
`RESULT_TOO_LARGE`; changing or splitting the filter can reduce its size.

### Swift ticket, history and inbox projections

`GET /v1/tickets` is the owner-only global `task_list` route with a complete closed
`view`. It applies across all non-archived projects. A compatibility call without a view
and without an explicit project still resolves its enrolled workspace scope.
The per-project
`GET /v1/projects/{project_id}/tickets` supports the same owner view or the inherited
unadorned scoped list. The closed view has required `surface`, `status_filter`,
`tag_filter`, `group_by`, `order_by`, and only the optional `tag_ids`, `tag_mode`,
`planned_assignee`, `actual_assignee`, `epic_id`, `triage_id`.
Per-project calls without a view return exactly
`{tasks,total,has_more,next_cursor,previous_cursor}`. With a view, return
`{schema_version:1,tickets_page:{query_key,content_cursor,tasks,scoped_count,matched_count,has_more,next_cursor,previous_cursor,triages,ordinary_ids,projects,statuses,tags,epics,filter_triages,outstanding_request_count,human_task_count,overview_requests,overview_request_count,service}}`.
Retain the source projection's ancillary facets, header and member shapes. Header and
ticket units spend distinct page slots; counts count distinct tickets, with and without
the original facets/text respectively. Include a header-only match wherever the Swift
Tickets or Archived view does. Overview and Trash omit Triage units. Preserve the Swift
sort/group order, including localized Triage labels, timestamp/ID ties and the original
storage order where used. The cursor seals the offset, ordered project set, scope and
generations, normalized query/filter/order/fields, page size, locale and matcher
version, and maximum relevant project or global content change. Use that exact content
fence for next and previous. Relevant content/scope/locale changes reset the cursor.
Other projects do not affect a scoped cursor unless they changed global coverage.

Use the [same substring predicate and visibility](schema.md#ticket-search) for counts and
pages for tickets. For Overview requests, use the eligible projects and the source
open-state predicate. Treat a missing state as empty. Exclude `answered`, `canceled`,
`cancelled`, `superseded` and `resolved`. Match the query using the same localized
substring matcher against request title, scoped ticket key and project name, in
that order with one space between fields and empty text for missing values.
Count all matching requests and take the first three by private insertion ordinal
across those projects in the same snapshot. Other surfaces return an empty preview
and zero. The status, tag, Epic and filter-Triage arrays each sort their own eligible
rows across projects by that ordinal, independently of configured display order.
`task_list` and `history_list` default to 200, clamped to 1–200. `history_list`
returns `{events,messages,has_more,next_cursor}` with one exact scoped subject, ordered
history, authorized message hydration and the source backup history projection. Its
seal includes the subject, mode, scope and current participant/grant generation.
`session_inbox` accepts an optional project and otherwise spans current eligible
projects. Use the authorized caller's ordered effective project list (or the one
explicit project). A current installation-wide orchestrator uses Swift's sorted
project-ID order. For each project emit visible deliveries by private insertion
ordinal. Apply current recipient/generation and message visibility, and accumulate
the source's malformed-row count. Return
`{deliveries,messages,skipped_malformed,native_recovery}` without external pagination
on the compatibility surface. Scan keyset chunks by project position and ordinal
in one coherent scope snapshot. Fail explicitly if a
negotiated transport cannot carry the complete reply. A separate paged endpoint needs
its own version and cannot silently replace the existing tool.

### Agents roster

`GET /v1/agents` requires a current owner-device grant. Page enrolled computers
in the installation. With `machine_id`, page that computer's sessions. Use
the reserved selector `machine_id=unknown` for visible retained sessions
without a verified machine link. Include that group on the computer page
when it has eligible sessions. Sessions default to their recorded current
state. `include_ended=true` on the session page also includes eligible
retained sessions. A missing heartbeat does not end a session. Both levels
accept the same optional `project_id`, `cursor` and `limit`. Apply coverage
before paging. A project query includes only its own eligible machine and
session links. All Projects can include an enrolled machine without links.

Return stable IDs, display labels and last verified contact or observation
time. Include provider and observation state for sessions. Keep paths,
credentials, process arguments and raw host data private. Use the standard
page envelope with stable keyset order, 25 rows by default, at most 50 and
at most 256 KiB per page. Bind continuations and ETags to the current owner
coverage, parent selector, query and relevant content. To see a session's
current claims, reuse the Tickets view's `actual_assignee` filter. Use the
ticket's context and health reads for attempts and progress.

### Agents received

`GET /v1/agents/{session_id}/received` requires a current owner-device grant
and visible session/project coverage. Refuse worker and machine tokens. Return
one bounded page of message and receipt rows for that exact session. Accept
optional `project_id`, `cursor` and `limit`. Use the roster page limits.
Order by project and optional ticket ID, then newest message first with a
stable receipt ID tie-breaker. Return the project, optional ticket ID and key,
current ticket status category, message ID, sender, recorded origin, time,
kind and an 8 KiB UTF-8 text preview with a truncation flag. Derive open or
History from current ticket status. No ticket is a separate group per
project. A reopen keeps the same IDs. Normal visibility and retention apply.

Join by exact project, message and recipient evidence before paging.
Include recipient generation and delivery ID if recorded, or the stable
reference to a historical routing entry. Preserve each copy, including
fenced deliveries. Return the recorded state, safe transport outcome and
available timestamps. Mere ticket involvement supplies no recipient evidence.
General saved-for-pickup messages stay in ticket history until a record
names this exact session. Only its explicit recorded acknowledgment supports
Received. Owner reads change no delivery state.

To read a selected full message pass `project_id` and `message_id` on the
same route, without page parameters. Recheck the same exact recipient
evidence and return the stored plain-text body as `text/plain; charset=utf-8`
with `no-store`. Use the existing bounded large-read limits. Keep raw host
data, proofs and credentials out of both representations.

Bind the page cursor and ETag to the exact session, query, eligible project
coverage, current grant generation and relevant content, including ticket
status. Historical generations require current authority and existing history
visibility. When the list query selects one project, return the current
`send_target.recipient_generation` when eligible, or `send_target: null`.
This is a display hint and write precondition. The signed command rechecks it.

### Application event stream

Use server-sent events because the app and machine readers consume committed changes in
one direction, and send commands separately. `GET /v1/events` accepts a scoped initial
cursor from bootstrap or `Last-Event-ID` on reconnect. Send one scoped `ready` event with the
frontier cursor as its event ID when caught up, even when replay is empty or spans several pages.
Without a cursor, establish the current position and send `ready` immediately. Return
`text/event-stream`, disable compression and proxy buffering, and send a comment heartbeat
every 15 s. Each `change` contains project, entity kind/ID, revision, change kind and
logical time where safe. No note text,
tokens or backend sequence. An event ID is a sealed cursor. Each visible change also
carries its stable opaque event UUID. The app can safely repeat an invalidation.
If a deployment enables same-incarnation switches, cover every outgoing cursor
frontier and event window with the
[durable publication proof](cache.md#database-switch-and-recovery). Check
its covered resource revision separately. Bootstrap
records its watermark and projections in the same DB snapshot. The client applies only
events newer than that covered snapshot, invalidates affected projections and refreshes
with ETags. Recheck scope at bounded send steps and at heartbeat. Close revoked streams.
On a broken or obsolete window, send `reset` if headers already went out, then close.
Clients stop reconnecting on auth refusal until credentials are refreshed. The server
limits one backlog page to 200 rows, 256 KiB and 5 s of write time; slow peers reconnect
using their last applied event ID. Ticket changes invalidate list and detail
reads. Use the refreshed projection for Triage headers and write preconditions.
Advance applied coverage only after the affected visible reads reconcile.
Where a caller lacks visibility, use internal cursor
advancement and bounded checkpoint frames with sealed tokens. See [cache](cache.md).

For Agents, reuse scoped message, delivery, session, claim, ticket and status
changes on this stream. A committed change to exact recipient evidence or a
receipt, including pickup, relay result, fence or acknowledgment, must
invalidate the affected project's Received pages on live delivery and replay.
Carry only the ordinary authorized invalidation metadata. Invalidate even
when the project revision is unchanged. Revalidate the roster on entry,
foreground return or manual refresh for machines without project links.
Apply normal scope and revocation rules to all reads and events.

## MCP transport

Serve one HTTPS endpoint `/mcp`. Support protocol 2026-07-28 by POST, with its protocol
headers and request metadata; for this profile return 405 on GET and forbid protocol
sessions. Reply with JSON or a request-scoped SSE result. Also support the 2025-11-25
and 2025-03-26 initialization paths for existing clients in a separate compatibility
handler at the same path, selected by the protocol initialization/header rules. For legacy
calls negotiate capabilities and protocol at initialize, bind a random MCP session to the
authenticated issuer/generation and implement GET/DELETE only for this handler. Keep legacy
state bounded to the transport and expire idle sessions after 30 min. None of these protocol
IDs confer a Checklist enrollment. Validate Origin if present against the configured
origin set. Permit only a valid session bearer token; reject an invalid origin or audience
before JSON parsing. This is a private pre-enrolled endpoint. The stdio shim provides the
host-specific bootstrap to agents. Direct HTTP clients need an enrolled bearer
and expiry/refresh handling; the endpoint provides no interactive OAuth flow.

`tools/list` projects the current principal's catalog. Notify changes through the negotiated
transport if the client supports it, otherwise reload after a scope/generation change.
`tools/call` goes through the same typed dispatch and authorization as HTTP. Return the
existing MCP success/error envelope as structured output and the compatible text content.
Tool/domain failures set `isError`; malformed JSON-RPC, unsupported protocol headers and
unknown RPC methods use protocol errors. Retain `checklist://service/status` and
`checklist://projects` with current auth and setup behavior. A disconnected verified workspace
may see limited `service_info` and the permitted first-project create. Never advertise
owner-only actions to enrolled workers or the pre-enrollment catalog. Existing tool
annotations and exact schemas travel with their owning package. Baseline catalog equality
includes each gated role and setup state. The [modern transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
and [legacy transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
were checked 1 December 2026.

## Route manifest

**Catalog** marks a model-visible source catalog or shim tool, including gated entries.
**App** marks a literal or resolved app service dispatch. A name can have both labels.
Host and Shim IPC mark transport-private methods. An empty source column marks an additional documented or handler route. All owner-origin
commands require the owner proof described in [auth](auth.md). Each exact HTTP pair
in the manifest has class **Client**, except `POST /v1/host/hooks/codex/confirm`
and `GET /v1/host/hooks/codex/pickup`, which have class **Shim private**. Machine
observation/lease/result pairs remain **Client** with machine-only auth. Rows with
no HTTP pair produce no forward. For path resources strip only scope/locator fields already consumed by
the router. Translate Finder paths on the client into object IDs, staging receipts or
machine-bound external references. Old local backup/restore paths become verified backup
IDs or staged manifests. Route status/taxonomy writes use the original compound preconditions.

### Sessions, communication and service

Both model catalogs exclude `codex_hook_confirm` and `codex_hook_pickup`. The
`agent_resolve` and `agent_message_send` names remain subject to existing setup and role
gates with the personal-assistant integration disabled. They confer no worker-name
lookup or contact. Workers use `message_send` with
`{"kind":"session","session_id":"<verified scoped session>"}` or omit the recipient for
current handlers. Any future authorized target-issuing route must be a typed POST with
scope, current generation and the exact 300 s lifetime.

The owner composer sends `POST /v1/commands/message_send` with `project_id`,
`body`, `kind=note`, the exact two-field `recipient` above,
`expected_recipient_generation` (decimal string) and optional `task_id`.
The existing `owner_command` purpose binds these fields and the command
admission. Only that verified proof supplies owner provenance.

In the same write transaction check recipient eligibility in the project
and the expected generation. If a ticket is present, require it to be
writable, in the project and outside Done and canceled. Use the ticket
fence for close/reopen. A refusal writes no message or dispatch. Reuse the
existing message and delivery receipt. Recover an uncertain reply through
the original admission pair. Legacy signed ticket notes keep their existing
arguments and rules.

Workers use the existing MCP `message_send` with an exact scoped session
and optional ticket, or omit the recipient for the ticket's holder and
Triage orchestrator. Only ordinary ticket notes can narrow `audience`.
Keep all required recipients for protected messages. Record agent provenance
from the enrolled caller. A note grants no authority or assignment and
creates no new conversation. An eligible native relay can wake an existing
thread under its own gate.

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| Agents groups and received | `GET /v1/agents`; `GET /v1/agents/{session_id}/received`. Owner-device-only, 6B registrar. | App |
| `connection_allow` | `POST /v1/commands/connection_allow` | App |
| `connection_revoke` | `POST /v1/commands/connection_revoke` | App |
| `delivery_host_status` | `GET /v1/queries/delivery_host_status` | Host |
| `delivery_pending` | Machine host leases exact job via `POST /v1/host/deliveries/lease`. | Host |
| `delivery_record` | Machine host records leased outcome via `POST /v1/host/deliveries/{delivery_id}/result`. | Host |
| `native_reply_record` | Machine host submits verified native reply evidence via `POST /v1/host/observations`. | Host |
| `tool_catalog` | MCP `tools/list`. No agent command route. | Shim IPC |
| `profile_create`, `profile_edit`, `profile_archive` | Drop profile administration. The cancelled named profile system has no active route; keep historical attribution. | Retained handler |
| `group_edit` | Handler alias. Use `epic_edit` or `triage_edit`; a group cannot change its kind. | Retained handler |
| `agent_message_send` | POST /v1/commands/agent_message_send. Keep the disabled personal-assistant path and its scoped refusal. Workers use exact session references with message_send. | Catalog |
| `agent_resolve` | GET /v1/queries/agent_resolve. Preserve gated historical not_found/unavailable or scope refusal. Create no routing target. | Catalog |
| `assistant_ack` | Drop. Cancelled assistant integration. |  |
| `assistant_connect` | Drop. Cancelled assistant integration. |  |
| `assistant_inbox` | Drop. Cancelled assistant integration. | Catalog |
| `assistant_projects` | Drop. Cancelled assistant integration. | Catalog |
| `changes_wait` | `GET /v1/events. SSE replaces the desktop long poll.` | App |
| `checklist_orchestrator_get` | `GET /v1/orchestrator` | App |
| `checklist_orchestrator_set` | `POST /v1/commands/checklist_orchestrator_set` | App |
| `codex_hook_confirm` | `POST /v1/host/hooks/codex/confirm`. Private shim hook scope only. | Shim IPC |
| `codex_hook_pickup` | `GET /v1/host/hooks/codex/pickup`. Private shim hook scope only. | Shim IPC |
| `command_status` | `GET /v1/commands/{command_id}` | Catalog, App |
| `history_list` | `GET /v1/projects/{project_id}/history` | Catalog, App |
| `human_request_answer` | `POST /v1/commands/human_request_answer` | App |
| `human_request_cancel` | `POST /v1/commands/human_request_cancel` | Catalog, App |
| `human_request_create` | `POST /v1/commands/human_request_create` | Catalog |
| `human_request_edit` | Docs alias; use human_request_revise. |  |
| `human_request_get` | `GET /v1/projects/{project_id}/requests/{request_id}` | App |
| `human_request_revise` | `POST /v1/commands/human_request_revise` | Catalog |
| `human_request_snooze` | `POST /v1/commands/human_request_snooze` | Catalog, App |
| `message_ack` | `POST /v1/commands/message_ack` | Catalog |
| `message_delivery_list` | `GET /v1/projects/{project_id}/messages/{message_id}/deliveries` | Catalog, App |
| `message_mentions_prepare` | `POST /v1/commands/message_mentions_prepare` | Catalog, App |
| `message_send` | `POST /v1/commands/message_send`. Worker MCP keeps its existing arguments. The Agents composer uses the signed owner form above. | Catalog, App |
| `operation_get` | `GET /v1/operations/{operation_id}` | Catalog, App |
| `operation_wait` | `GET /v1/operations/{operation_id}/wait` | Catalog |
| `orchestrator_designation_apply_answer` | `POST /v1/commands/orchestrator_designation_apply_answer` | Catalog |
| `service_info` | `GET /v1/service` | Catalog, App |
| `session_attach_task` | `POST /v1/commands/session_attach_task` | Catalog |
| `session_inbox` | `GET /v1/projects/{project_id}/inbox` or `GET /v1/queries/session_inbox` for current eligible projects | Catalog |
| `session_list` | `GET /v1/projects/{project_id}/sessions` | Catalog |
| `session_register` | Use POST /v1/auth/agents/enroll. A signed host proof is required; the MCP compatibility input never supplies authority. Resolve binding first and retain the registration reply. | Catalog |
| `session_update` | `POST /v1/commands/session_update` | Catalog |

### Files, retention and operations

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `archive_storage_settings` | `POST /v1/commands/archive_storage_settings` | Catalog, App |
| `attachment_add` | `POST /v1/commands/attachment_add` | Catalog, App |
| `attachment_cleanup_preview` | POST /v1/commands/attachment_cleanup_preview. Admits a durable preview operation. | Catalog, App |
| `attachment_list` | `GET /v1/projects/{project_id}/tickets/{task_id}/attachments` | Catalog, App |
| `attachment_missing_list` | `GET /v1/queries/attachment_missing_list` | Catalog |
| `attachment_missing_settle` | `POST /v1/commands/attachment_missing_settle` | Catalog |
| `attachment_original` | Docs representation. Use attachment_read with original. |  |
| `attachment_preview` | Docs representation. Use attachment_read with preview. |  |
| `attachment_read` | POST /v1/commands/attachment_read for authorized original/preview lease or GET /v1/queries/attachment_read for metadata. MCP tool selects by representation. | Catalog, App |
| `attachment_read_release` | `POST /v1/commands/attachment_read_release` | Catalog, App |
| `attachment_update` | `POST /v1/commands/attachment_update` | Catalog, App |
| `backup_attention_dismiss` | `POST /v1/commands/backup_attention_dismiss` | Catalog, App |
| `backup_create` | `POST /v1/commands/backup_create` | Catalog, App |
| `backup_incomplete_preview` | POST /v1/commands/backup_incomplete_preview. Admits a scoped preview operation. | Catalog |
| `backup_incomplete_retire` | `POST /v1/commands/backup_incomplete_retire` | Catalog |
| `backup_pin` | `POST /v1/commands/backup_pin` | Catalog, App |
| `backup_prune` | `POST /v1/commands/backup_prune` | Catalog, App |
| `backup_prune_preview` | POST /v1/commands/backup_prune_preview. Admits a scoped preview operation. | Catalog, App |
| `backup_retention_apply_answer` | Legacy POST. Returns `BACKUP_RETENTION_ANSWER_REFUSED` with `owner_settings_required` for a locally proved answer or `answer_from_other_installation` for an imported or pre-restore answer. | Catalog |
| `backup_retention_get` | Owner-only `GET /v1/queries/backup_retention_get`. Includes the installation's `backup_keep_count`. | Catalog, App |
| `backup_retention_set` | `POST /v1/commands/backup_retention_set`. Signed owner admission over `{"backup_keep_count":2}`, with no project scope. Accepts an integer between 1 and 2,147,483,647. A decrease queues a prune through the existing worker lane. | Catalog, App |
| `backup_retention_status` | `GET /v1/queries/backup_retention_status` | Catalog |
| `cleanup_job_cancel` | `POST /v1/commands/cleanup_job_cancel` | Catalog, App |
| `cleanup_job_get` | `GET /v1/queries/cleanup_job_get` | Catalog |
| `cleanup_job_list` | `GET /v1/queries/cleanup_job_list` | Catalog, App |
| `cleanup_job_retry` | `POST /v1/commands/cleanup_job_retry` | Catalog, App |
| `development_build` | POST /v1/commands/development_build. Fixed approved Mac host capability only; advertise unavailable until qualified. |  |
| `development_status` | `GET /v1/queries/development_status. Only observes the approved host receipt.` |  |
| `diagnostics_summary` | `GET /v1/queries/diagnostics_summary` | Catalog, App |
| `export_project` | `POST /v1/commands/export_project` |  |
| `import_commit` | `POST /v1/commands/import_commit` | Catalog |
| `import_preview` | POST /v1/commands/import_preview. Preview over staged opaque upload. | Catalog |
| `import_receipt_get` | `GET /v1/queries/import_receipt_get` | Catalog |
| `import_rollback` | `POST /v1/commands/import_rollback` | Catalog |
| `restore_create` | `POST /v1/commands/restore_create` | App |
| `restore_preview` | POST /v1/commands/restore_preview. Signed owner request over managed backup ID or staged opaque upload. | App |
| `source_execution_get` | `GET /v1/queries/source_execution_get` | Catalog |
| `source_review_execute` | Drop execution. Retired Swift executor. Keep historical source evidence and receipts. | Catalog |
| `storage_missing_list` | `GET /v1/queries/storage_missing_list` | Catalog |
| `storage_missing_settle` | `POST /v1/commands/storage_missing_settle` | Catalog, App |
| `storage_status` | `GET /v1/queries/storage_status` | App |
| `ticket_cleanup_preview` | Drop. Retired lifecycle command. Use ticket_cleanup_receipts for pass history and the clear schedule resource. |  |
| `ticket_cleanup_receipts` | `GET /v1/queries/ticket_cleanup_receipts` | Catalog, App |

### T3 Code host adapter

6B uses the approved machine broker and T3's CLI in the running `t3code`
container. Reuse native bindings, worker jobs and receipts. Host commands use
an argument vector and stdin for message text. Targets come from the verified
project and native bindings. An agent never gets the CLI's administration
context or container control socket. See [host identity](auth.md#machines-and-sessions).

On Nalgrove, installed `t3 v0.1.14-nightly.20261201.5580` has these CLI
arguments and fields. Use non-waiting start and send.

| Host call | Result fields used |
|---|---|
| `t3 thread start --json --provider <instance> --model <model> <project> -` | `threadId`, `projectId`, nullable `runId`. |
| `t3 thread show --json --messages 0 <thread>` | `thread`, `messages`, `error`. Use `thread.threadId`, `thread.projectId`, `thread.providerInstanceId`, `thread.status`, nullable `thread.activeRunId` and optional `thread.link` only as scoped evidence. |
| `t3 thread send --json <thread> -` | `threadId`, `messageId`, `runId`, `status`, `delivery`. Count only a matching, qualified `started` or `queued` result as a relay handoff. |

**Start in T3** uses the owner-only `POST /v1/commands/t3_thread_start`
with signed `project_id`, `task_id`, `expected_revision`, `machine_id`,
`t3_project_id` and `binding_digest`. The preview supplies the approved
target and its digest from the same verified binding. Compute the digest
as lowercase hex SHA-256 over a JCS object with `machine_id`,
`t3_project_id`, `environment_id`, `workspace_identity` (the verified
canonical workspace identity), `provider` (Codex or Claude),
`provider_instance_id` and `model` (the exact model ID).
Use the same owner proof and operation recovery as other external commands.

At admission, verify the open ticket at the signed revision and compare
the signed digest with the current approved binding. Carry the same digest
in the existing machine lease route's typed `t3_thread_start` job. Under the
launch fence, before invoking T3 or passing the scoped prompt, recheck the
open ticket at the signed revision and compare the current binding with
that digest again. Refuse a missing, changed or ambiguous binding. Refuse
when the host cannot keep the verified target fixed through dispatch. Run
in the verified environment and workspace and pass the checked provider
instance and model explicitly. Use the host observations route for the
result and bind it to the operation, lease and current machine generation.
Record only the host-returned ID with a matching project. The start and
self-attachment are separate facts. Neither assigns, claims or changes Triage
membership. After a lost dispatch reply, keep the original operation unknown
until reconciled. Replay never starts a second thread for that intent.

**Open in T3** uses the configured T3 HTTPS origin and the pinned web
client's `/threads/{environmentId}/{threadId}` route, only with host-verified
IDs. Validate any link against the same approved origin and exact IDs before
returning it as a display hint on the linked ticket or session. Never put
credentials or pairing codes in a link. T3 authorizes its own navigation.

**Relay** uses the existing machine delivery lease and result. At dispatch,
require an ordinary relay-eligible note at most one hour old, created
after the route became active. Include its original time. Check the current
recipient, native binding, lease and grants before calling `t3 thread send`.
Serialize admission by T3 environment and thread across recipient generations.
Require evidence that there is no pending item for the thread and none of
Checklist's prior dispatches is unresolved. Keep one pending item at most.
Use T3's queue mode with no interrupt or separate wake. A host handoff is
Relayed. Only the exact recipient's Checklist acknowledgment is Received.
Keep MCP pickup for expired, ineligible, refused or uncertain native routes
and work health. Send follows dispatch; there is no timed wake or poll.

The pinned `show` output does not expose the complete pending queue.
A status or an active run field alone cannot prove an empty queue.
Keep relay on MCP pickup unless a supported host observation and admission
can qualify the one-pending-item rule, including an item from outside
Checklist. Do not inspect T3's database or enable a partially proved relay.

Check `t3 --version` and validate the pinned JSON shape and target on use.
An unavailable or unsupported capability reports its reason and uses
MCP-only. Invalid output after a possible external effect is unknown.
Never redispatch an unknown effect from a fresh receipt. Independent
provider enrollment can still work when T3-specific identity is unavailable.

### Claims, review and work

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `batch_claim` | `POST /v1/commands/batch_claim` | Catalog |
| `batch_complete_passing` | `POST /v1/commands/batch_complete_passing` | Catalog |
| `batch_discard` | `POST /v1/commands/batch_discard` | Catalog |
| `batch_get` | `GET /v1/projects/{project_id}/batches/{batch_id}` | Catalog |
| `batch_list` | `GET /v1/projects/{project_id}/batches` | Catalog |
| `batch_prepare` | `POST /v1/commands/batch_prepare` | Catalog |
| `batch_release` | `POST /v1/commands/batch_release` | Catalog |
| `batch_retriage_remaining` | `POST /v1/commands/batch_retriage_remaining` | Catalog |
| `batch_review_record` | `POST /v1/commands/batch_review_record` | Catalog |
| `batch_submit` | `POST /v1/commands/batch_submit` | Catalog |
| `codex_thread_start` | `POST /v1/commands/codex_thread_start` | Catalog |
| T3 thread start | `POST /v1/commands/t3_thread_start`. Signed owner ticket action. | App |
| `direction_waive` | `POST /v1/commands/direction_waive` | Catalog |
| `finding_severity_set` | `POST /v1/commands/finding_severity_set` | Catalog |
| `finding_waive` | `POST /v1/commands/finding_waive` | Catalog, App |
| `release_set_complete` | `POST /v1/commands/release_set_complete` | Catalog |
| `review_batch_inputs` | `GET /v1/queries/review_batch_inputs` | Catalog |
| `review_context` | `GET /v1/projects/{project_id}/review-requests/{review_request_id}/context` | Catalog |
| `review_draft_save` | `POST /v1/commands/review_draft_save` | Catalog |
| `review_draft_submit` | `POST /v1/commands/review_draft_submit` | Catalog |
| `review_evidence_add` | `POST /v1/commands/review_evidence_add` | Catalog |
| `review_prepare` | POST /v1/commands/review_prepare. Read-only preparation with scoped inputs. | Catalog, App |
| `review_record` | `POST /v1/commands/review_record` | Catalog |
| `review_request` | `POST /v1/commands/review_request` | Catalog, App |
| `work_checkpoint` | `POST /v1/commands/work_checkpoint` | Catalog, App |
| `work_child_accept` | `POST /v1/commands/work_child_accept` | Catalog |
| `work_claim` | `POST /v1/commands/work_claim` | Catalog, App |
| `work_delegate` | `POST /v1/commands/work_delegate` | Catalog |
| `work_handoff` | Docs umbrella. Use work_handoff_offer or work_handoff_accept. Withdraw uses guarded work_recover if supported by the baseline; otherwise refuse as the baseline. |  |
| `work_handoff_accept` | `POST /v1/commands/work_handoff_accept` | Catalog |
| `work_handoff_offer` | `POST /v1/commands/work_handoff_offer` | Catalog |
| `work_health_get` | `GET /v1/projects/{project_id}/tickets/{task_id}/health` | Catalog |
| `work_health_respond` | `POST /v1/commands/work_health_respond` | Catalog |
| `work_recover` | `POST /v1/commands/work_recover` | Catalog, App |
| `work_release` | `POST /v1/commands/work_release` | Catalog, App |
| `work_scope_adjust` | `POST /v1/commands/work_scope_adjust` | Catalog |
| `work_submit` | `POST /v1/commands/work_submit` | Catalog, App |
| `work_takeover` | `POST /v1/commands/work_takeover` | Catalog |
| `workspace_page` | `GET /v1/workspace` | Catalog, App |

### Project and ticket projections and edits

`epic_delete` runs the [bounded deletion proof](schema.md#epic-deletion) and preserves
the source conflict codes. The route requires the current Epic revision.

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `epic_create` | `POST /v1/commands/epic_create` | Catalog, App |
| `epic_delete` | `POST /v1/commands/epic_delete` | Catalog |
| `epic_edit` | `POST /v1/commands/epic_edit` | Catalog, App |
| `epic_list` | `GET /v1/projects/{project_id}/epics` | Catalog |
| `epic_save` | Docs alias. Route create to epic_create and update to epic_edit. |  |
| `group_membership` | `POST /v1/commands/group_membership` | Catalog, App |
| `policy_acknowledge` | `POST /v1/commands/policy_acknowledge` | Catalog, App |
| `policy_apply` | `POST /v1/commands/policy_apply` | Catalog |
| `policy_get` | `GET /v1/projects/{project_id}/policy` | Catalog, App |
| `policy_preview` | POST /v1/commands/policy_preview. Read-only validation with an inline body. | Catalog |
| `policy_propose` | `POST /v1/commands/policy_propose` | Catalog, App |
| `project_archive` | `POST /v1/commands/project_archive` | Catalog, App |
| `project_create` | `POST /v1/commands/project_create` | Catalog, App |
| `project_edit` | `POST /v1/commands/project_edit` | Catalog, App |
| `project_icon_clear` | `POST /v1/commands/project_icon_clear` | Catalog, App |
| `project_icon_import` | `POST /v1/commands/project_icon_import` | Catalog, App |
| `project_list` | `GET /v1/projects` | Catalog, App |
| `project_resolve` | `GET /v1/queries/project_resolve. Resolve a registered workspace from host proof/binding; no server path discovery.` | Catalog |
| `project_settings_get` | `GET /v1/projects/{project_id}/settings` | Catalog |
| `project_settings_save` | `POST /v1/commands/project_settings_save` | Catalog, App |
| `relation_import` | `POST /v1/commands/relation_import` | Catalog |
| `relation_list` | `GET /v1/projects/{project_id}/tickets/{task_id}/relations` | Catalog |
| `snapshot` | `GET /v1/workspace/bootstrap` | App |
| `status_create` | `POST /v1/commands/status_create` | Catalog, App |
| `status_edit` | `POST /v1/commands/status_edit` | Catalog, App |
| `status_retire` | `POST /v1/commands/status_retire` | Catalog, App |
| `tag_create` | `POST /v1/commands/tag_create` | Catalog, App |
| `tag_edit` | `POST /v1/commands/tag_edit` | Catalog, App |
| `tag_retire` | `POST /v1/commands/tag_retire` | Catalog, App |
| `task_archive` | `POST /v1/commands/task_archive` | Catalog, App |
| `task_bulk_edit` | `POST /v1/commands/task_bulk_edit` | Catalog, App |
| `task_bulk_undo` | `POST /v1/commands/task_bulk_undo` | Catalog, App |
| `task_complete` | `POST /v1/commands/task_complete` | Catalog, App |
| `task_context` | `GET /v1/projects/{project_id}/tickets/{task_id}/context`. The app supplies selected project; owner-only unbound lookup by exact global task ID is `GET /v1/queries/task_context` with the inherited UI projection modes. | Catalog, App |
| `task_create` | `POST /v1/commands/task_create` | Catalog, App |
| `task_edit` | `POST /v1/commands/task_edit` | Catalog, App |
| `task_get` | `GET /v1/projects/{project_id}/tickets/{task_ref}` | Catalog, App |
| `task_handoff_prepare` | POST /v1/commands/task_handoff_prepare. Local app composes using scoped prepared context. |  |
| `task_link` | `POST /v1/commands/task_link` | Catalog, App |
| `task_list` | `GET /v1/projects/{project_id}/tickets`; owner global projection at `GET /v1/tickets`. | Catalog, App |
| `task_purge` | `POST /v1/commands/task_purge` | Catalog |
| `task_purge_preview` | `POST /v1/commands/task_purge_preview` | Catalog |
| `task_transition` | `POST /v1/commands/task_transition` | Catalog, App |
| `taxonomy_get` | `GET /v1/projects/{project_id}/taxonomy` | Catalog |
| `triage_create` | `POST /v1/commands/triage_create` | Catalog, App |
| `triage_edit` | `POST /v1/commands/triage_edit` | Catalog, App |
| `triage_list` | `GET /v1/projects/{project_id}/triages` | Catalog, App |
| `triage_membership` | Docs alias. Route changes to group_membership. |  |
| `triage_orchestrate` | `POST /v1/commands/triage_orchestrate` | Catalog, App |
| `triage_save` | Docs alias. Route create to triage_create and update to triage_edit. |  |
| `triage_transition` | `POST /v1/commands/triage_transition` | Catalog, App |

### Media

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `media_adopt_suggestion` | `POST /v1/commands/media_adopt_suggestion` | App |
| `media_approved_examples` | `GET /v1/queries/media_approved_examples` | App |
| `media_bulk_apply` | `POST /v1/commands/media_bulk_apply` | App |
| `media_bulk_get` | `GET /v1/queries/media_bulk_get` | App |
| `media_bulk_prepare` | `POST /v1/commands/media_bulk_prepare` | App |
| `media_bulk_selection` | `GET /v1/queries/media_bulk_selection` | App |
| `media_context_approve` | `POST /v1/commands/media_context_approve` | App |
| `media_context_reconcile` | `POST /v1/commands/media_context_reconcile` | App |
| `media_decide` | `POST /v1/commands/media_decide` | App |
| `media_decision_list` | `GET /v1/queries/media_decision_list` | Catalog |
| `media_decision_withdraw` | `POST /v1/commands/media_decision_withdraw` | App |
| `media_example_read_lease` | POST /v1/commands/media_example_read_lease. Lease. | App |
| `media_example_read_release` | POST /v1/commands/media_example_read_release. Release. | App |
| `media_follow_up_record` | `POST /v1/commands/media_follow_up_record` | Catalog |
| `media_intake_capture` | `POST /v1/commands/media_intake_capture` | Catalog, App |
| `media_intake_confirm` | `POST /v1/commands/media_intake_confirm` | Catalog, App |
| `media_intake_get` | `GET /v1/queries/media_intake_get` | Catalog, App |
| `media_intake_preview` | `POST /v1/commands/media_intake_preview` | Catalog, App |
| `media_intake_revise` | `POST /v1/commands/media_intake_revise` | Catalog, App |
| `media_item_counts` | `GET /v1/queries/media_item_counts` | App |
| `media_item_create` | `POST /v1/commands/media_item_create` | App |
| `media_item_get` | `GET /v1/queries/media_item_get` | App |
| `media_item_link_task` | `POST /v1/commands/media_item_link_task` | Catalog, App |
| `media_item_page` | `GET /v1/queries/media_item_page` | App |
| `media_material_reference_adopt` | `POST /v1/commands/media_material_reference_adopt` |  |
| `media_navigation` | `GET /v1/queries/media_navigation` | App |
| `media_original_read` | POST /v1/commands/media_original_read. Grants a short-lived authorized handle. | App |
| `media_publication_preview` | POST /v1/commands/media_publication_preview. Read-only validation with an inline body. | App |
| `media_rework_create` | `POST /v1/commands/media_rework_create` | Catalog, App |
| `media_rework_preview` | `GET /v1/queries/media_rework_preview` | Catalog, App |
| `media_round_archive` | `POST /v1/commands/media_round_archive` | Catalog, App |
| `media_round_cancel` | `POST /v1/commands/media_round_cancel` | Catalog, App |
| `media_round_create` | `POST /v1/commands/media_round_create` | Catalog, App |
| `media_round_delete` | `POST /v1/commands/media_round_delete` | Catalog, App |
| `media_round_deletion_get` | `GET /v1/queries/media_round_deletion_get`. Observe active deletion or the latest stored scoped round receipt, including when the round is a tombstone. | Catalog, App |
| `media_round_finish` | `POST /v1/commands/media_round_finish` | Catalog, App |
| `media_round_get` | `GET /v1/queries/media_round_get` | Catalog |
| `media_round_header` | `GET /v1/queries/media_round_header` | App |
| `media_round_link_task` | `POST /v1/commands/media_round_link_task` | Catalog, App |
| `media_round_list` | `GET /v1/queries/media_round_list` | Catalog |
| `media_round_page` | `GET /v1/queries/media_round_page` | App |
| `media_round_publish` | `POST /v1/commands/media_round_publish` | Catalog, App |
| `media_round_send_result` | `POST /v1/commands/media_round_send_result` | App |
| `media_round_successor` | `POST /v1/commands/media_round_successor` | Catalog, App |
| `media_suggest` | `POST /v1/commands/media_suggest` | Catalog |
| `media_suggestion_dismiss` | `POST /v1/commands/media_suggestion_dismiss` | App |
| `media_type_adopt` | `POST /v1/commands/media_type_adopt` | Catalog, App |
| `media_type_adopt_starter` | `POST /v1/commands/media_type_adopt_starter` | Catalog |
| `media_type_create` | `POST /v1/commands/media_type_create` | Catalog, App |
| `media_type_get` | `GET /v1/queries/media_type_get` | Catalog, App |
| `media_type_list` | `GET /v1/queries/media_type_list` | Catalog |
| `media_type_restore` | `POST /v1/commands/media_type_restore` | Catalog |
| `media_type_retire` | `POST /v1/commands/media_type_retire` | Catalog, App |
| `media_type_revise` | `POST /v1/commands/media_type_revise` | Catalog, App |

`restore_create` stages and verifies an isolated target first. It never replaces a running
server's writable database through the app. Production promotion is the explicit recovery
procedure in [migration](migration.md). Historical assistant artifacts, storage families,
host exchange frames and status payload fields in the old MCP documentation are data,
not additional public tools.
