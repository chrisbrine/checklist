# HTTPS and MCP API

The contract version is v1. Request and result field names retain the current reachable
Swift schemas in [the MCP contract](../mcp-contract.md) and [prepared schemas](../../contracts/README.md).
Use the installed source catalog as the baseline when an older prose row proposes a different
name. Port each tool's closed schema, description, annotations, conditional fields and known
errors with its domain group. The route manifest below is exhaustive for the source catalog
and shim, including gated and retired methods. Documented representations and aliases are
called out. A role sees only its enabled tools; absence from a catalog grants no call bypass.

The server and CLI keep and store exact JSON number text without rounding digits. The decoder may normalize exponent spelling. JSON requests and staged project import documents reject numbers that cannot round to a finite binary64 value. They also reject the reserved object keys `$serde_json::private::Number` and `$serde_json::private::RawValue` at any depth. These failures use the existing invalid-JSON or invalid import error. Integer readers treat `-0` as zero, including for JSON-RPC IDs and revisions. Canonicalization for signed inputs refuses integers that cannot safely round-trip through its binary64 representation.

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
On both ticket list routes, pass the compound ticket view as `filter={"view": …}`
encoded as above. Percent-encode spaces in ticket search text as `%20`. A plus
in the query is literal. The legacy raw `view` parameter still accepts form-encoded
query values, including `+` for spaces.
For media item pages and counts, the compound object carries item predicates
and an optional `list` object. For approved examples and rework preview, it
carries `examples` and `items` respectively. The shared transient arena admits
decoded query JSON before parsing. Exhaustion returns HTTP 429. Each query JSON
value is limited to depth 64 and 1 MiB of decoded charge (256 bytes per node plus
four times its bytes); a larger value returns `INVALID_INPUT`.

| HTTP surface | Class | Access and result |
|---|---|---|
| `GET /health/live`, `GET /healthz` | Client | Process liveness. |
| `GET /health/ready`, `GET /readyz`, `GET /metrics` | Operator | Dependency readiness and private metrics. |
| `GET /v1/service` | Client | Pre-pairing installation identity, authority epoch, version and enabled capabilities. |
| `GET /v1/workspace/bootstrap` | Client | Authenticated project projection and its event cursor. |
| `GET /v1/workspace`, `GET /v1/owner/workspace` | Client | Owner-device Needs You, Activity, Overview, and admission projections. |
| `GET /v1/agents/roster`, `GET /v1/agents/{session_id}/overview` | Client | Owner-device grouped roster and scoped session overview. |
| `GET /v1/projects/{project_id}/tickets/{task_ref}` | Client | A scoped resource. The manifest lists other typed resources. |
| `GET /v1/queries/{name}`, `POST /v1/commands/{name}` | Manifest | These are route families. Forward only concrete names assigned a class by the manifest. |
| `POST /v1/command-admissions` | Client | Mint a new command UUID and admission proof for an authenticated logical principal. An ordinary call has an empty body. An enrolled workspace broker can also request file-scope admission. |
| `POST /v1/auth/issuers/{issuer_id}/host` | Client | Signed owner association of a live machine issuer with a physical computer. |
| `POST /v1/auth/computers/{computer_id}/rename` | Client | Signed owner change of a physical computer's display name. |
| `POST /v1/auth/issuers/{issuer_id}/grants` | Client | Signed owner replacement of capabilities on an existing live machine's grants. |
| `GET /v1/commands/{command_id}`, `GET /v1/operations/{operation_id}` | Client | The issued principal's scoped command and durable operation. Command paths require a valid command UUID. |
| `GET /v1/operations/{operation_id}/wait` | Client | Same terminal result or present state with `wait.finished=false`. It starts no new operation. Requires same principal and original scope. |
| `GET /v1/projects/{project_id}/objects/clear-schedule`, `POST /v1/projects/{project_id}/objects/clear-schedule/{schedule_id}/apply` | Client | Read an immutable schedule by ordinal. Apply the reviewed identity with a signed owner command. See [objects](objects.md#ticket-closure-and-trash). |
| `GET /v1/projects/{project_id}/objects/clear-schedule/results/{job_id}` | Client | Owner's scoped clear job result, paged by ordinal. |
| `POST /v1/projects/{project_id}/uploads`, `POST /v1/projects/{project_id}/uploads/{upload_id}/commit` | Client | Authorize and finalize exact staged bytes. A commit can return an operation. Leased downloads come from the resource's read command. |
| `POST /v1/projects/{project_id}/uploads/{upload_id}/reissue` | Client | Replace the PUT transfer for an exact retained upload reservation before its first admission. |
| `GET /v1/backups/{backup_id}`, `POST /v1/backups/{backup_id}/export` | Client | Scoped receipt or signed owner's portable manifest and exact-version handles. Recovery artifacts are restore-channel only. |
| `GET /v1/projects/{project_id}/exports/{export_id}/parts/{part_id}` | Client | The current owner grant and `manifest_sha256` authorize a short-lived URL for this exact portable part. |
| `POST /v1/host/observations`, `POST /v1/host/deliveries/lease`, `POST /v1/host/deliveries/{delivery_id}/result` | Client | Machine-only native evidence, bounded lease and exact fenced result. The [T3 adapter](#t3-code-host-adapter) reuses these routes. |
| `GET /v1/events`, `POST /mcp` | Client | Application SSE and MCP Streamable HTTP, respectively. |
| `POST /v1/integrations/credentials/stage` | Client | Owner-signed or trusted broker; non-journaled, `Cache-Control: no-store`; forwards secret payload to `checklist-integration-edge` and returns a 5-minute single-use `credential_handle`. |
| `POST /v1/integrations/app-flow/start` | Client | Owner-only (`HUMAN_CHANNEL_REQUIRED` for non-owners); returns GitHub App manifest JSON, registration URL and state for guided app setup. |
| `GET /v1/integrations` | Browser | Verified private gateway ingress only (`projects_read`); read-only `schema_version: 1` projection with scoped strong ETag and `Cache-Control: no-store`, omitting all credentials and setup metadata. |
| `POST /v1/integrations/webhooks/gitea/{link_id}` | Client (HMAC nudge) | Dedicated Gitea webhook nudge verified by constant-time `X-Gitea-Signature` HMAC-SHA256 (`401 INTEGRATION_WEBHOOK_SIGNATURE_INVALID` on mismatch, no bearer auth); discards body and starts/joins a per-project check run. |
| `GET /mcp`, `DELETE /mcp` | Compatibility only | Negotiated legacy session with valid headers and current enrolled authority on a separately mounted compatibility handler. |

Machine approval and native enrollment carry capabilities as a canonical sorted set in
the signed payload. An explicit set accepts unique names known to the assembled
service and has no separate count limit. The reserved set `["full"]` is signed and
stored in the same form. Any set with `full` and another name is invalid.

The assembled service resolves `full` against the action declared by each route at
call time. Capabilities added in later releases become available through an
existing full grant. A worker session whose attestation (or owner replacement),
session grant and workspace grant are all exactly `["full"]` also holds the
reviewer and orchestrator roles, so `tools/list` and calls include the review and
Triage orchestration tools (owner, 6 December 2026). The machine ceiling, workspace,
project, permission, session generation, revocation, native binding, reviewer
independence and claim checks still apply. An explicit set keeps its exact roles.
Owner-only routes, owner answers and approvals, changes to `agent_rule_changes`
and private host authority (`codex_handoff_report`) still require their own
channel.

Strong ETags include the decimal revision and an opaque digest of installation ID, store
incarnation, authority epoch, issuer/scope and generation, representation parameters and
the representation bytes or an invariant that uniquely determines them. Authenticate
and evaluate authorization, revision, representation and tag in the same primary DB
snapshot. A legacy numeric tag is a miss. Same-revision resources across recovery or
different authorized representations cannot return 304. The response includes the
current revision for existing write preconditions. A 304 preserves the covered snapshot.
`If-None-Match: *` supplies no scoped validator for a 304. Attachment metadata,
media reads and complete intake reads require an exact current scoped tag.

Require `Cache-Control: no-store` on every response with a live capability, claim token,
challenge, credential, authorized file URL or cursor, except the ticket page cursors
described below. Other scoped reads may use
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

### Owner inbox

`GET /v1/workspace?surface=requests&owner_inbox_status=open&limit=50` returns
`data.owner_inbox` with `version: 1`, `status`, `actionable_count`, `rows`,
`has_more` and `next_cursor`. A page has at most 50 rows. Worker and machine
credentials cannot read it. The open count and list use the same eligibility
rules and primary snapshot. Snoozed and answered pages contain Human Requests
and carry the current open count. The cursor binds the project grants, owner
device, status, limit, keyset position and row snapshot. It expires after 24
hours. A relevant change returns `CURSOR_RESET`.
Needs You holds requests, approvals and ticket reviews only. Pending media
decisions are a separate list: add `owner_inbox_kind=media` with
`owner_inbox_status=open`. It uses the same envelope, and `actionable_count`
then counts media items. Any other status, an item ID or a project ID with
that kind is refused with HTTP 400. The browser route takes the same key.
Responses use `Cache-Control: no-store`. Omitting the owner inbox selector
uses the request-only projection. Workspace bootstrap remains the route for
project and event-stream bootstrap.

The [shared Needs You reads](web-client.md#milestone-2--scoped-read-projections-and-web-workspace) use browser authority or the owner prefix `/v1/owner/web`. For those audiences `GET /v1/projects/{p}/requests/{r}?more=1` opts into the extended detail. Append `/answers`, `/files?kind=…` or `/recipients?answer=…` to the request path for separate cursor pages. Each page binds its request and selector. Request history in detail is capped at 1 MiB. Answer pages aim for 2 MiB and allow a single larger answer under the 4 MiB ceiling. Recipient pages permit 256 KiB. Structured working directories, proofs, storage keys and delivery identifiers never appear on these routes. The native owner route still supplies the exact signing context.

The [shared Tickets, Epics and Triages reads](shared-tickets-design.md#read-contract) use the same browser authority or owner prefix `/v1/owner/web` with no new capabilities and no new writes. `GET /v1/projects/{p}?more=1` and `GET /v1/projects/{p}/tickets/{t}/attachments?more=1` opt into extended fields (`default_view` and attachment metadata) while leaving replies without `more=1` byte-for-byte unchanged for older Mac Media review clients. Eleven additional read paths are registered across `checklist-wire`, `checklist-api-identity` (41 total owner-web GET paths before CL-865 F, 44 after), and `checklist-web-core`: `/triages/{g}/stays`, `/triages/{g}/batches`, `/batches/{b}` (`members` cursor), `/tickets/{t}/requests` (requires both `ticket_detail_read` and `needs_you_read`), `/tickets/{t}/health`, `/tickets/{t}/earlier-files`, `/tickets/{t}/sources`, `/tickets/{t}/submissions`, `/tickets/{t}/submissions/{m}`, `/messages/{m}`, and `/messages/{m}/deliveries`. `TicketSources`, `Note`, and `NoteDeliveries` return `Cache-Control: no-store` with no `ETag`; `Note` and `NoteDeliveries` enforce the shared `visible_note.sql` rule and return uniform 404 responses for hidden, invalid, or foreign records. These reads now use the service projections. `Projects?state=archived` lists granted archived projects. History takes exactly one parent, `task_id` or `triage_id`. The ticket list accepts `surface=trash` for retained tickets. The detail of a trashed ticket omits work and relation information. Clients talking to an older service may receive HTTP 400 `INVALID_INPUT` for an unsupported extension.

Ticket summaries and details carry the next step computed for that ticket. For a current submission, an empty frozen list of required review gates means zero gates. A missing or stale submission uses the current project policy. The page displays these results and sends the displayed revision when it asks the Mac to open a form.

### Shared workspace reads (CL-865)

Shared Agents, Activity, Overview, Summary and Project Info reads serve both
authenticated browser readers and the native desktop prefix `/v1/owner/web`
through one route registration and decoder contract (44 total owner-web GET
paths):

- `GET /v1/agents/roster` and `GET /v1/agents` accept optional `view=work`
  (in addition to existing `project_id`, `machine_id`, `include_quiet`,
  `include_ended`, `limit`, `cursor`) to opt into grouped current-work rows
  while preserving default rows when omitted.
- `GET /v1/workspace/activity` accepts optional `project_id`, `text`, `limit`
  and `cursor`. Requires `projects_read`, `ticket_detail_read` and
  `events_read`. Non-cacheable (`Cache-Control: no-store`, no `ETag`).
- `GET /v1/workspace/overview` requires `surface` (`overview` or one of the 8
  focused groups) and accepts optional `project_id`, `since` (with `overview`
  or `completed_since`), `limit` and `cursor` (focused groups only). Requires
  `projects_read` and `tickets_read`. Work health and recent reviews also
  require `ticket_detail_read`. In a combined read a denied group returns only
  `{"available":false}`. A focused read of a denied group is forbidden.
  Project counts sort by open tickets descending, then natural project name,
  insertion order and ID before the 20-project preview or focused page.
  Focused groups default to 50 rows. Non-cacheable.
- `GET /v1/workspace/overview/summary` accepts optional `project_id`, `text`,
  `limit` and `cursor`. Requires `projects_read` plus `tickets_read` and/or
  `needs_you_read`, scoping each slice independently. Ticket search defaults
  to 25 rows, excludes Triage units and only searches briefs and visible notes
  with detail access. The first three matching requests accompany the full
  `overview_request_count`, including `overview_snoozed_count`. The matching
  `overview_actionable_count` does not replace the global Needs You badge.
  Non-cacheable.
- `GET /v1/projects/{p}` accepts optional `view=info` (mutually exclusive with
  `more=1`) for authorized display facts without settings or policy editing.
  Only owner-web receives origin, verified workspace label and cleanup facts.
  Revalidation includes the complete authorized representation.

The shared list counts open requests in active projects, with the same owner rule as the native inbox and the browser's installation exclusions. Neither spelling of canceled enters any list, search or count. Extended detail maps both to `canceled` with no actions. Old detail gives 404 for canceled requests and for protected requests that lack a truthful target. A form change cannot relabel a saved answer. Missing and oversized historical forms are reported as `not_kept` and `too_large`.

To search Human Requests, add nonempty `text` (up to 4,000 bytes) to
`surface=requests`. Matching covers request text, messages visible to the owner
and saved responses. An optional `project_id` must have a live owner grant.
Select `owner_inbox_status=open` (the default), `snoozed` or `answered`.
Results use the `owner_inbox` envelope with an exact filtered `total`, up to 50
rows and query-bound `next_cursor` and `previous_cursor`. The search keeps the
status's normal visibility rules. Media and enrollment items remain available
through their existing projections.

`GET /v1/workspace?surface=activity` accepts optional `project_id`, `text`,
`limit` (1–50), and `cursor`. A project selector requires a live grant and can
select an archived project. The default covers the owner's active projects.
The search matches event kind and reason case-insensitively, including the kind
with underscores rendered as spaces. The response contains `workspace_version: 1`,
`surface: "activity"`, `rows`, exact filtered `total`, `has_more`,
`next_cursor`, and `previous_cursor`. Rows show the newest visible project
events first and include their exact ID, project, kind, time and up to 256
characters of the recorded reason. Installation-only events and other
payload fields are omitted. Pages carry the original event cutoff and bind
the normalized query, owner device, project grants, active project coverage,
and retention window. A changed binding returns `CURSOR_RESET` while the
requested project is still authorized. Responses use `Cache-Control: no-store`.

`GET /v1/workspace?surface=overview` returns `workspace_version: 1`,
`surface: "overview"`, and initial group pages in `groups`. Use an optional
live `project_id` grant to select a project. The groups include exact project ticket
counts, ready tickets for pickup, queued review gates, work attention, and the
latest three verdicts per project. A UTC
`since` adds tickets still Done whose recorded completion is newer than the cutoff.
The initial pages contain up to five pickup or review tickets per group,
12 recent verdicts and 20 completions. Fetch a focused page with
`surface=project_counts`, `needs_pickup`, `needs_review`, `needs_active`, `needs_quiet`,
`needs_recovery`, `recent_reviews`, or `completed_since`.
Each project count row has `id`, `project_id` and `ticket_count`. The count covers current Overview
tickets and includes zero-count projects. The combined response includes the first 20 project counts.
Work pages include up to five rows each in the combined response. They use the ticket's
active attempt, current session and grant state, recorded waits, and the attempt's
checkpoint and accepted-child progress. An active agent attempt without a reported wait
becomes quiet after 30 minutes without a checkpoint or substantive progress. Blocked tickets
and attempts with ended, revoked or unresolved handlers appear in recovery attention. Rows
with a recorded active attempt expose a bounded `active_work` summary. Claim changes
and native closure keep their existing authority requirements.
Focused pages accept `limit` (1–50) and `cursor`. Keep the same `since` on
every completion page. Each group reports its exact total and previous and
next cursors. The cursor fences the group's ordered projection as well as
the live owner grant and query. These reads do not grant work, review or
host authority. Responses use `Cache-Control: no-store`.

`GET /v1/workspace?surface=admission` returns the installation's effective
`write_admission` (`writable` or `read_only`), the last recoverable successful
change, an exact `pending_count`, and up to 20 queued or running operations.
The authenticated owner's original-device receipts define the feed within
live project grants and the current store incarnation. Pending operations must
still match the current project grant generation. Select an exact project with
`project_id`. Use `command_status` or `operation_get` for the full receipt and
its authorized result. The feed returns IDs, methods, states and dates.
Responses use `Cache-Control: no-store`.

Rows carry `kind`, `id`, `project_id`, `project_name`, `title`, `status` and
available ticket metadata. A linked owner review uses the review request ID as
`id` and gives the Human Request as `request_id`. Media rows carry `round_id`,
`round_state` and `target_id`. The inbox includes items pending an owner
decision on a published target and ready Draft items whose adopted media
definition enables `layout.review_in_draft`. An open or snoozed Human Request
with an explicit media item link owns that attention.

For the first signed owner publication of a Draft with `layout.review_in_draft`,
the round's `observed_context_token` also commits to the ready set ordered by
item ID. The digest covers each item ID and revision and its Draft target ID
and revision. Under the project work fence, publication verifies the current
set and rejects a selection that omits ready items or includes unready items.
The preview still lists all Draft rows and marks individual readiness.

The owner `media_item_get` response puts object-backed evidence in `originals`.
It also includes an `inline_evidence` array. Each entry has `kind: "inline"`,
`candidate_id`, `slot_id`, `target_id`, `target_revision`, `size` in UTF-8 bytes
and the lowercase hex `sha256` of those bytes. Inspect the matching
`candidates[].slots[].text` as returned, including its whitespace and Unicode,
against that size and digest before signing for the target. Inline entries
do not need an object-read lease.

`POST /v1/commands/media_example_read_lease` accepts an owner bearer and
`{project_id,round_id,target_id,decision_id,reference_id,seconds?}`. The round
is the display round. The target and decision must still name a historical
owner-accepted example of the same media type in that project. The reference
must name an active typed original of the winning candidate. The server
checks the managed bytes against their recorded size and digest before locking
and rechecking the exact selection and live grant. `seconds` is 1–300,
default 300. The response returns `lease_id`, `expires_at`, the exact
attachment ID, version, name, size and digest, and scoped transfer headers
and URL. Responses use `Cache-Control: no-store`.

`POST /v1/commands/media_example_read_release` accepts `{project_id,lease_id}`.
The owner device and its current grant must match the media reader hold,
including a hold returned by `media_original_read`. Release closes new
transfer admissions immediately. An admitted transfer keeps its cleanup
protection through completion or its deadline. The response has `closed: true`
and the hold `state` (`active` or `released`).

`GET /v1/queries/media_bulk_selection` is an owner read. Supply `project_id`
and `round_id` as ordinary query fields. The canonical base64url `filter`
parameter contains `{list,item_ids}` or `{list,filter}`. The server evaluates
the selection in the current list order before paging, using the same list
and filter rules as the item list. The response includes the round state and
revision, observed context token, manifest ID and digest when published, and
the selected published entries with exact item revisions, targets and review
bases. `selected_count` counts those entries. `unpublished` counts the
matching draft-only rows. Foreign or missing explicit IDs refuse the read.
Oversized results return `RESULT_TOO_LARGE` as a whole.

The owner request detail adds `owner_actions` and `inspection_targets`.
Saved responses include their exact `continuation_message_id` when a single
matching note belongs to the same project, ticket, request and response.
Imported responses use their retained owner note provenance. A missing
or ambiguous note leaves the response without a delivery link.
An owner context read without agent selectors resolves the Human Request's
exact review target and returns `task`, `review_request`, `target_manifest`
and `direction_cursor`. A key or machine grant approval still uses the existing
typed signed route. Enrollment rows record approvals already made by the owner.
The pending approval selector is reserved for an actual pending proposal.

### Deployment route set

The server TLS listener serves only **Client** method/path pairs from the
resource table, auth list and manifest. A placeholder is one validated path
segment. The **Manifest** aliases above add no entries. **Operator** HTTP paths
stay on the internal listener, and **Shim private** paths stay on the private
host ingress. The route registry rejects conflicting class assignments for an
exact pair. Keep each pair's auth checks. Nalgrove serves only modern `POST /mcp`.
Match the raw path before decoding and reject alternate encoded route aliases.
Each auth path below has class **Client** and allows only POST.

- `/v1/auth/owner/pair/challenge`, `/v1/auth/owner/pair/finish`, `/v1/auth/owner/challenges`, `/v1/auth/owner/enrollments`
- `/v1/auth/owner/reauth/challenge`, `/v1/auth/owner/reauth/finish`
- `/v1/auth/machines/enrollments`, `/v1/auth/machines/pair/challenge`, `/v1/auth/machines/pair`
- `/v1/auth/agents/challenge`, `/v1/auth/agents/enroll`
- `/v1/auth/token/challenge`, `/v1/auth/token/refresh`
- `/v1/auth/issuers/{id}/revoke`, `/v1/auth/issuers/{id}/key-approvals`, `/v1/auth/project-grants/{project_id}/{issuer_id}/revoke`

Device or machine rotation and additional-device approval use the same typed
pair/approval commands and exact approved key/purpose. Offline recovery stays on
the restricted admin socket (class **Operator**, no HTTP forward). See the
[deployment boundary](architecture.md#network-route-and-log-boundary) for the private
shim ingress, operator listener and transfer origin.

#### Integration edge bridge (private internal network)

The dedicated `checklist-integration-edge` process serves the exact paths below
exclusively on the private internal server↔edge bridge (class **Integration edge**).
Every `/internal/integration-edge/*` path requires HMAC-SHA256 bridge authentication
(`X-Checklist-Edge-Timestamp`, `X-Checklist-Edge-Signature`), rejects percent-encoded
or non-canonical paths, responds with `Cache-Control: no-store`, and is refused on
client and browser origins.

| HTTP surface | Class | Access and result |
|---|---|---|
| `GET /health/live`, `GET /health/ready` | Integration edge | Process liveness and readiness probes on the edge listener. |
| `GET /internal/integration-edge/health` | Integration edge | Bridge-authenticated health, pinned `server_id`/`store_incarnation`, active key version and registered provider list. |
| `POST /internal/integration-edge/stage-credential` | Integration edge | Bridge-authenticated credential staging or app-flow code exchange inside the edge; returns a single-use 5-minute `credential_handle` (never plaintext). |
| `POST /internal/integration-edge/consume-handle` | Integration edge | Bridge-authenticated atomic handle consumption bound to caller, provider and `connection_id`; returns opaque AEAD `credential_ciphertext` and key version for PostgreSQL storage. |
| `POST /internal/integration-edge/execute` | Integration edge | Bridge-authenticated dispatch for leased provider work (`validate_credential`, `list_scopes`, `list_changed_items`, `fetch_item_full`, `download_attachment`, `apply_action`) using edge-only AEAD decryption or in-memory Fleet vault resolution. Returns `409 OAUTH_REFRESH_REQUIRED` when a renewable `oauth_token` access token is within its 5-minute renewal margin or rejected/expired upstream; normalizes `validate_credential` expiry to long-term refresh expiry for renewable bundles. |
| `POST /internal/integration-edge/refresh-oauth` | Integration edge | Bridge-authenticated secret-free `grant_type=refresh_token` rotation strictly inside the edge for GitHub (`https://github.com/login/oauth/access_token`) and Sentry (`https://sentry.io/oauth/token/`); decrypts the `oauth_token` bundle under connection AAD, refuses redirects, rejects scope downgrades, re-encrypts the rotated token bundle under the active key version, and returns opaque `credential_ciphertext_b64`, `credential_key_version` and long-term `expires_at` for server-serialized CAS persistence. |

The owner reauthentication challenge route admits up to eight requests at once per API
process and returns 429 when those slots are busy. It issues up to four challenges for
one device in a 120-second window. At the limit it returns a current, unused
challenge for that device without issuing a new one. It returns 409 if all four
slots are occupied and none has a current, unused challenge. Finishing requires
the registered presence key and consumes the challenge once. Challenge and
credential responses use `no-store`.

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
Use 400 invalid input, 401 absent/expired auth, 403 insufficient grant, owner channel or
`OWNER_PROOF_REFUSED`,
404 absent/hidden resource, 409 domain conflict, 410 retired receipt, 412 revision conflict,
413 body/output too large, 429 backpressure and 503 dependency/maintenance unavailability.
Transient PostgreSQL lock, serialization, or deadlock contention (`55P03`, `40001`, `40P01`)
returns HTTP 503 `STORE_UNAVAILABLE` with `Retry-After: 1` and
`details: {"reason":"lock_contention","retryable":true,"retry_after_ms":500,"lookup_tool":"command_status"}`
(`CL-512`).
Unknown outcomes carry the original command ID. Use `Retry-After` for a timed refusal when
known. A caller reconciles `unknown` with the original receipt.
`GET /v1/commands/{command_id}`, `GET /v1/operations/{operation_id}`,
`GET /v1/operations/{operation_id}/wait`, and uncertain or write error replies include a
credential-free `reconciliation` block (`outcome`, `definitive`, optional `method`/`project_id`/
`command_id`/`operation_id`, `identity_scope`, `next_read`, and `stop_condition`; `CL-661`).
If projection fails after a committed command, return its ID and recorded outcome,
or `RECEIPT_UNAVAILABLE` with its ID. Its `details` always has `reason`, `retryable`
and `next_step`; see [unavailable receipts](../mcp-contract.md#unavailable-receipts-and-bounded-batch-results-cl-610-cl-622).
The client retains recovery under that same ID.
An authenticated original owner device can recover the ID after losing its
project grant. A POST replay must match the committed method, scope and intent
digest. A command or operation lookup must match the original device's journal.
The ID-only refusal carries no result.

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

An enrolled workspace broker requests file-scope admission with
`{"file_scope":true}`. For a frozen claim, it also supplies
`"batch_claim":{"project_id":"…","batch_id":"…"}`. The reply includes the
current session and workspace binding for host signing. A batch reply supplies
only its frozen paths and access modes in member order, under the current
phase-specific `batch_claim` grant for that project. The claim still checks
the batch revision, policy, membership and signed coordinates at execution.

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

For signed `media_bulk_apply`, the stored plan supplies each chunk's command ID.
The server validates the owner proof, project, exact plan and chunk before
admitting that ID. The client supplies the reserved ID instead of minting a new one.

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

For `review_evidence_add`, the originating reviewer supplies the report bytes
and current claim credential to the inline worker. After admission, a worker-job
lock timeout allows up to four lease attempts in fresh transactions. On a lock,
deadlock or serialization rollback, the handler reauthorizes and reads the
original receipt. A database failure reading that receipt returns
`RECEIPT_UNAVAILABLE` with its command ID. Check the original receipt and the
bound evidence on the exact attempt and manifest before taking further action.

After the previous HTTP runtime drains, startup reconciles semantic commits
first. An original queued report with a matching accepted command in the current
store, a ready job that never held a lease, and no prior execution or uncertain
outcome receives `OPERATION_INTERRUPTED` with `command_outcome:"rejected"`.
Replay `review_evidence_add` with its original `command_id`, admission proof and
unchanged arguments. The operation keeps its original ID. If the original claim
token or admission proof is gone, the reviewer can submit an authorized report
with a fresh command ID after confirming a definite rejection for every pending
copy, checking the current target for existing bound evidence, and obtaining
current credentials for the same active attempt. A rotated claim token changes
the request digest. A running or uncertain operation still requires
reconciliation against its original receipt.

Only the request drives a report operation; no background worker resumes one.
The inline worker renews its 30 s job lease between steps, and each object
step has its own deadline (12 s to stage the bytes, 18 s for the copy). A
step that misses its deadline defers the job and returns the accepted receipt.
If the request ends early (the client disconnects, the handler fails, or the
service stops), the job keeps an ended lease. Reclaim (CL-618, CL-625): each
operation worker turn settles a `review_evidence_add` or `batch_review_record`
operation whose job lease or deferral ended, or whose job was never leased,
more than 60 s ago; both requests claim the job right after admission.
`attachment_add` and `upload_commit`
never lease their job; each drive stamps the job's `available_at`, and the turn
settles one whose last drive started more than 5 min ago (the slowest live
commit copy took 7.7 s for 704 MiB). Every other queued method has a service
worker that reclaims its own expired leases. Startup settles every such job
whose lease or deferral has ended, without the grace, because the previous
drivers have stopped. A live driver holds its row locks, or for an upload
commit has stamped a recent drive, and is skipped. The operation fails with
`OPERATION_INTERRUPTED`, keeps its ID, and is recoverable for 30 days; a
running one also reports an unknown outcome. The job becomes `suspended` with
`last_error_code="OPERATION_LEASE_EXPIRED"` and a new lease epoch, so the old
driver can no longer publish. Replay with the original `command_id`, admission
proof and arguments readmits the same operation and drives it again; within
the 60 s grace the replay instead reclaims the ended lease and resumes in
place. The upload reservation, staged bytes and copy are reused, so a resumed
copy is never written twice. Before admitting a managed upload commit or staged
`attachment_add`, the server verifies stalled PUT admissions (`finished_at IS NULL`)
against S3 and stamps `edge_ended_at`/`proxy_ended_at`/`finished_at` automatically when
exact bytes are present; managed commit refusals include `details.upload_reconciliation`
(`transfer_state`: `in_flight|pending_publication|failed_transfer|expired|access_revoked|changed_bytes`,
`retryable`, `next_step`; `CL-571`). Authenticated `GET /v1/commands/{command_id}` replies for
staged `attachment_add` also include `attachment_recovery` (`resume_stage`:
`unstarted|uncertain|failed|committed`, `resumable`, `staged_upload`, `task_id`, `task_key`, `name`,
`expected_sha256`, `size`, `description`, `expires_at`, `upload_state`, `transfer_finished`;
`CL-573`) so restarted brokers can resume interrupted uploads across re-enrollment without
re-uploading. If the replay is interrupted again or its upload
reservation has expired, check the target for bound evidence and send the
report with a new command ID.

If the holder uses `work_takeover` to recover its own review, the service
records a successor attempt. Recheck the reviewer, gate, request, manifest and
bound evidence after that transition. Attribute the fresh report to the
successor and retain the earlier attempt and command IDs in the incident record.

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
when scoped. Zero takes one authorized snapshot. A positive wait rechecks scope
and reads the receipt serially. A read that finishes before the deadline supplies
an immediate terminal reply, or an immediate reply with `wait.finished=false`
if the operation is still pending and the next 250 ms poll would wake within
50 ms of the deadline or later. The same delay and margin apply to transient lock
and serialization retries. If a retry cannot fit, return `STORE_UNAVAILABLE`
without receipt data. The deadline bounds each scoped read, including authorization
and hydration. At expiry the service drops any outstanding read before polling it
again and returns `STORE_UNAVAILABLE` without receipt data. Disconnect or wait
never cancels, restarts or acknowledges work.

Keep inspectable success and failure receipts for at least 30 days from their terminal
time, subject to source removal and protected references. An expired body always
yields `COMMAND_RESULT_EXPIRED` from `command_status`, `operation_get` and
`operation_wait`, including canonical error bodies. Retain the digest tombstone for
the store lifetime. An expired failure cannot readmit work. The transaction that
publishes a result or selected-file preview obeys the [removal fence](schema.md#removal-fences).
After revocation, the original owner device can recover a proved command ID.
The service returns `RECEIPT_UNAVAILABLE` with that ID and no result. An agent
denied access at the receipt scope check receives HTTP 403 and `FORBIDDEN`. An
authorized lookup of a purged result returns HTTP 410 and `COMMAND_RESULT_EXPIRED`.

Exact owner ticket reads, ticket context and exact Triage reads expose
`owner_note_destination`. The observation includes the project and subject IDs,
whether the destination is writable, the current recipients and an opaque token.
A signed `message_send` can pass this token as `expected_destination`. The
writer checks the unsliced handler and orchestrator route under the project work
fence before applying the note's audience. A changed token returns
`RECIPIENT_CHANGED` before delivery. Agent calls cannot use this owner field.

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
Receipt retrieval resolves the original canonical command UUID under the caller's
logical principal. An operation ID resolves to the same command and project before
its method-specific authorization runs. A supplied project must match. Detached
bodies also match the payload ID and retained state in the command journal. Status and
wait reads never rotate claim tokens. Same-intent command replay can rotate the token
for a claim bound to the current authorization generation. An operation wait takes nonnegative `wait_seconds`, capped at 45 seconds.
The MCP `operation_wait` tool uses `timeout_seconds` for the same bounded read.
An authorized media deletion status can include `data.waiting_reason` while
an earlier project deletion or attachment import recovery holds it.
Batch review publication uses one operation bound to the original admission.
The caller supplies the exact original command again after a recoverable retry.
Claim tokens stay in the authenticated request. The gate returns
`BATCH_REVIEW_RETRY` with `command_outcome: "not_committed"` after a safe rollback.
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

Both HTTP list routes return summary ticket rows, including Triage members in
`tickets_page.tasks`. A row carries `id`, `project_id`, `key`, `title`,
`revision`, `status_id`, `status_name`, `status_category`, `status_reason`,
`priority`, `kind`, `readiness` and `tags` with ID, name and color.
It includes `epic_id`, `triage_id`, `triage_name`, `triage_entered_at`, the
kind of `planned_assignee`, and the labels `assignee_display`, `holder_display`
and `orchestrator_display` when available. `active_attention` and `work_health`
carry flags. While an attempt holds the ticket, `waiting_for_resource` (its resource
wait) and `active_progress` (its latest checkpoint progress) carry whitespace-collapsed
previews of at most 200 characters, and `active_progress_truncated` is `true` when the
progress preview was cut. They come only from the active attempt, so a checkpoint
without a wait, a submit, a release or a takeover clears or replaces them, and they
never change `status_category` or the counts (CL-734). `prerequisite_blockers` is
empty or contains one
`{"required":true,"satisfied":false}` indicator. `attachment_count` counts
linked attachments. Owner calls also include `note_count` and `request_count`.
`created_at`, `updated_at`, `closed_at`, `order`, `archived` and `trashed`
describe placement in the list. Missing optional values may be omitted. The
inherited `fields` selector returns the requested fields that are present in
the summary and always retains ID, key and revision.

The list search still uses the stored text and its existing visibility rules.
`GET /v1/projects/{project_id}/tickets/{task_ref}` provides the full ticket,
including the brief and acceptance. The app calls it when a ticket opens.
MCP `task_list`, `triage_list` and `project_list` return compact rows unless the
call passes `detail_level=full` or `fields` (CL-639). Their named compatibility reads,
`GET /v1/queries/<tool>`, keep the full row projection and their existing field
selection unless the query passes `detail_level=compact`. See
[compact list rows](../mcp-contract.md#compact-list-rows-cl-639).

Retain the source projection's ancillary facets, header and member shapes. Header and
ticket units spend distinct page slots; counts count distinct tickets, with and without
the original facets/text respectively. Ticket pages are bounded by row count. The app
requests 25 rows and reads the complete response at any byte size. Clients should request
the next page as the reader approaches the end. Both HTTP lists send
`Cache-Control: private, no-cache` and a strong, scoped ETag for first and
continuation pages. A matching `If-None-Match` returns 304 after the server checks
current authority and any submitted cursor. Each 200 has its own tag, bound to the
grant generation, query, cursor and content fence. On pages that carry cursors,
tags revalidate only in their hour of issue so clients refresh the tokens before
they expire. Pages containing
Overview Human Request forms use `no-store`. Include a header-only match wherever the Swift
Tickets or Archived view does. Overview and Trash omit Triage units. Preserve the Swift
sort/group order, including localized Triage labels, timestamp/ID ties and the original
storage order where used. The cursor seals the offset, ordered project set, scope and
generations, normalized query/filter/order/fields, page size, locale and matcher
version, and maximum relevant project or global content change. Use that exact content
fence for next and previous. Relevant content/scope/locale changes reset the cursor.
Other projects do not affect a scoped cursor unless they changed global coverage.
Owner project lists and global ticket pages use the current device's live project
grants. A scoped ticket page uses its requested project for project metadata, facets,
and request and assignment counts. Grant changes invalidate earlier global cursors.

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
in one coherent scope snapshot. If a carry lock times out, include
`carry_pending=true` and return the authorized current-generation records.
More carried records can appear on a later read. Fail explicitly if a negotiated
transport cannot carry the complete reply. In MCP, supplying `limit`, `cursor` or `attempt_id` opts into
pagination. The page uses delivery insertion order across the authorized selection.
`attempt_id` matches the delivery's recipient attempt. The default page size is 50
(including `limit: 0`), capped at 200 and subject to the response byte budget.
An integer-valued `limit` such as `1.0` or `-0` counts as that integer; any other
value returns `INVALID_INPUT` with `details.field` `limit`.
Return `has_more,next_cursor` in addition to the compatibility fields. Reuse the
same project and attempt selectors with the cursor. The cursor is bound to the
recipient and current grant generations and expires after 24 hours. On the
deduplicated `view=actionable|history|all` surface (CL-1024), never emit
`message_ack` `next_actions` or unread counts for deliveries whose
`recipient_authorization_generation` differs from the caller's current
generation or whose project denies `message_ack`: suppress un-ackable stale
deliveries from `view=actionable` (surfacing `resume_required`,
`stale_generation_pending_resume`, `native_recovery` and safe `work_resume` /
`triage_orchestrate(action="resume")` `next_actions` while carry-over waits on
resuming an orchestration or attempt, and carrying newly unblocked receipts on
resume pickup), keep prior-generation deliveries truthfully visible in
`view=history` and `view=all` without `message_ack` or current-generation
`notification_ref`, and keep `message_ack` refusing stale-generation delivery
IDs with `FORBIDDEN` and zero writes.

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

Session links include retained exact routing or delivery evidence under the
selected project coverage. The roster and Received exclude the same invalid
messages, invalid delivery copies, and purged or trashed tickets from retained
evidence. `observed` reports a verified contact time. The
recorded lifecycle decides whether a session is current. A continuation whose
covered results changed returns `CURSOR_RESET`. Pages with a next cursor are
`no-store` so a client does not cache a cursor past its validity window.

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
available timestamps. A queued copy with a recorded native `held`, `refused`
or `expired` observation uses that state and the delivery update time. Keep the
separate transport outcome even when the socket write succeeded. Mere ticket
involvement supplies no recipient evidence.
General saved-for-pickup messages stay in ticket history until a record
names this exact session. Only its explicit recorded acknowledgment supports
Received. Owner reads change no delivery state.

To read a selected full message pass `project_id` and `message_id` on the
same route, without page parameters. Recheck the same exact recipient
evidence and return the stored plain-text body as `text/plain; charset=utf-8`
with `no-store`. The limit is 8 MiB. Reserve the exact length against the
shared response budget before fetching the body in the authorized snapshot. Keep raw host
data, proofs and credentials out of both representations.

Bind the page cursor and ETag to the exact session, query, eligible project
coverage, current grant generation and relevant content, including ticket
status. Historical generations require current authority and existing history
visibility. When the list query selects one project, return the current
`send_target.recipient_generation` when eligible, or `send_target: null`.
This is a display hint and write precondition. The signed command rechecks it.

Roster and Received read indexed keysets. The server records revisions for
covered roster selectors and recipient projects in the same transactions as
their source changes. The page reads those revisions in its authorized snapshot.
Retained routing omissions are indexed when their source message changes.

### Application event stream

Bootstrap returns `{"data":{"projects":[…]},"event_cursor":"…"}`. It reads the
active authorized project summaries and seals the event frontier in the same primary
snapshot. The response is `no-store`. Send its opaque token as `?cursor=` on the first
connection, or use `Last-Event-ID` to resume. A request supplies one cursor source.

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
On a broken or obsolete window, send `reset` if the connection has sent headers
and the original stream authority still holds, then close.
Clients stop reconnecting on auth refusal until credentials are refreshed. The server
limits one backlog page to 200 rows and 256 KiB. Before handing off each group of
complete frames, it rechecks the credential and the cursor's scope and window on the
primary. Each group is at most 96 KiB. Once the socket can write, recheck the
credential and coverage before handing bytes to it, including data buffered by
HTTP or TLS. A refused check closes the connection and discards any remaining
output. A pending or incomplete write has 5 s to finish, including its authority
check. The stream idle timeout is 30 s so the 15 s heartbeat can complete its
primary and transport checks. Slow peers reconnect using their last applied event ID. Ticket changes
invalidate list and detail reads. Use the refreshed projection for Triage headers and write
preconditions.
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

The client listener serves protocol 2026-07-28 by POST at `/mcp` with its protocol
headers and request metadata. It refuses legacy requests and protocol session headers.
Reply with JSON or a request-scoped SSE result. A separately mounted compatibility
handler supports 2025-11-25 and 2025-03-26. For legacy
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
Trusted Checklist brokers and clients may negotiate a single internal wire representation
on modern (`2026-07-28`) `POST /mcp` `tools/call` requests with the opt-in header
`checklist-mcp-result-format: structured-v1` (CL-724). Duplicate or malformed values return
HTTP 400; absent headers, legacy `2025-*` sessions, and unrecognized future tokens fall back
to the full dual representation (`content` plus `structuredContent`). When negotiated, the
server echoes `checklist-mcp-result-format: structured-v1` on the JSON or SSE response and
omits the duplicate JSON-serialized `content[0]` text mirror while retaining any trailing
non-duplicate content blocks (such as the pending-notes pickup line), enforcing authorization,
decoded and expanded 16 MiB public reply bounds, `FrameBudget` memory charging, and
backpressure through final serialization. The client transport compatibility boundary
reconstructs `content[0]` from the exact `structuredContent` bytes before returning the
public MCP reply and safely refuses oversized expansions (`RESULT_TOO_LARGE` for reads,
`RECEIPT_UNAVAILABLE` preserving `command_id` and applied state for durable command receipts).
When a tool accepts `project_id`, a supplied value must be a valid project identifier.
Tool/domain failures set `isError`; malformed JSON-RPC, unsupported protocol headers and
unknown RPC methods use protocol errors. Retain `checklist://service/status` and
`checklist://projects` with current auth and setup behavior. A disconnected verified workspace
may see limited `service_info` and the permitted first-project create. An enrolled worker
with the capability also sees `project_create` (CL-585). Never advertise
owner-only actions to enrolled workers or the pre-enrollment catalog. Existing tool
annotations and exact schemas travel with their owning package. Baseline catalog equality
includes each gated role and setup state. The [modern transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
and [legacy transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
were checked 1 December 2026.

Scoped MCP `service_info` checks the explicit project against the live broker grant
and uses the enrollment's home project for its Triage, recovery and host notice reads
when the selector is omitted. `caller.project_resolution` is the resolution that
`project_resolve` returns (CL-637); `caller.project_id` is set only when that
resolution selects a project, and `caller.home_project_id` names the home project.
`caller.checklist_orchestrator` is null, or the caller's current designation with the
designated methods its home grant allows and the store's project count (CL-532).
`GET /v1/service` remains an unscoped installation diagnostic. The Rust diagnostic
observes writer transaction age from PostgreSQL and does not collect completed holds.
A modern MCP status request authenticates and reads on a committed snapshot
without the writer admission fence, so it answers during a maintenance hold;
mutations still take the fence. Its `native_recovery` covers the selected project.
The Rust Codex preparation checks an optional ticket revision and returns the
opaque verified workspace binding under `host_request.workspace`. The desktop
broker resolves that binding locally and reports its observed result separately.
The fallback `owner_step` names the Mac app's Codex continuation panel, which
appears only after a non-start is recorded.

## Route manifest

**Catalog** marks a model-visible source catalog or shim tool, including gated entries.
**App** marks a literal or resolved app service dispatch. A name can have both labels.
Host and Shim IPC mark transport-private methods. An empty source column marks an additional documented or handler route. All owner-origin
commands require the owner proof described in [auth](auth.md). An invalid proof for a fresh
command receives HTTP 403 with `OWNER_PROOF_REFUSED` and no command receipt. Only this
owner-proof error establishes refusal before admission.

Each exact HTTP pair in the manifest has class **Client**, except `POST /v1/host/hooks/codex/confirm`
and `GET /v1/host/hooks/codex/pickup`, which have class **Shim private**. Machine
observation/lease/result pairs remain **Client** with machine-only auth. Rows with
no HTTP pair produce no forward. For path resources strip only scope/locator fields already consumed by
the router. Translate Finder paths on the client into object IDs, staging receipts or
machine-bound external references. Old local backup/restore paths become verified backup
IDs or staged manifests. Route status/taxonomy writes use the original compound preconditions.

### Sessions, communication and service

Published MCP catalogs exclude `codex_hook_confirm`, `codex_hook_pickup`, `agent_resolve` and
`agent_message_send` across worker, reviewer and orchestrator roles; direct MCP `tools/call`
fails closed with `TOOL_UNAVAILABLE` (zero writes). Neither is a known agent capability, and
personal-assistant grants stay disabled (cancelled 22 Oct 2026, CL-3/CL-22); historical wire/HTTP
contracts remain disabled only and confer no worker-name lookup or contact. Workers use
`session_list`, `message_mentions_prepare` and `message_send` (`{"kind":"session","session_id":"<verified scoped session>"}`
or omitted for current handlers); any future authorized target-issuing route must be a typed POST with scope, current generation and the exact 300 s lifetime.

The owner-device roster at `GET /v1/agents/roster` accepts `project_id`,
`include_quiet`, `cursor` and `limit`. The limit counts projects, defaults to 25
and accepts 1–50. Responses are bounded to 256 KiB. The `data` object contains
`items` and a nullable `next` cursor. Projects are ordered by name and ID and
contain only computers with visible agents. Computers are ordered by name and
ID. Active agents come first, ordered by label and session ID within each state.
Each agent's work is ordered newest first and limited to its current
implementation and review claims and Triage orchestration in that project.

An agent is active in a project when it has current work there or has made
verified contact in the last two hours. Quiet agents are included only with
`include_quiet=true`. This display filter has no effect on a session or
claim. Ended, closed and revoked sessions are excluded. Observation times are
in UTC. The computer fields are `computer_id`, `name`, `platform` and
`name_source`. Issuers associated with the same physical host UUID appear
under the same computer. An authenticated machine reports its display name
automatically on credential refresh, broker enrollment or hint connection.
An associated computer uses its stored name with `name_source: "reported"`.
For an older verified attestor without host
metadata, the read derives a stable ID and a short attestor label. Without
machine evidence the ID is `"unknown"` and the name is `"Host identity
unavailable"`. Both fallback names carry `name_source: "derived"`. Unrecorded
platforms and contact times are `"unknown"` and `null` respectively. An owner
coverage, query and content-bound ETag supports
`If-None-Match`. Pages with a continuation use `Cache-Control: no-store`.

`GET /v1/agents/{session_id}/overview` returns the agent fields at the top of
`data`, with `computer`, `projects` and the first `received` page from the
same snapshot. Its `computer` carries the same physical identity, name and
platform as in the roster. Pass `project_id` to scope the work, project list
and received page to that project. Both reads require an owner-device grant.

An owner can associate an existing issuer, rename a physical computer, or
replace existing machine capabilities using the signed routes in
[Machines and sessions](auth.md#machines-and-sessions). Each changed operation
keeps its prior values in owner-attributed history. The receipt data includes
`changed`. A fresh matching request returns `changed: false`.

The agent command `POST /v1/commands/session_update` accepts the optional
`roles` array alongside `project_id` and `expected_revision`. Use
`{"ticket_id":"…","role":"tester","note":"…"}` for a ticket, use `triage_id`
for an orchestration, or omit both target keys for a session statement. Each
entry targets the caller's own current claim or orchestration when specified.
Accepted roles are `orchestrator`, `implementer`, `reviewer`, `tester`,
`planner` and `other`. The note accepts up to 120 characters or null. A new
statement replaces the previous statement on its target. `role: null` clears
it. The two owner reads return the statement as `stated_role` separately from
the verified work `role`. Statements grant no authority.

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

For an explicit agent-to-session send to a pickup-only enrollment, the primary
commits a Checklist system note for the sender alongside the original queued
inbox copy. The sender reads it through the ordinary scoped inbox. Its
`delivery_notice` records the original `message_id`, exact
`recipient_session_id`, `reason: "not_connected"` and
`delivery_status: "saved_for_pickup"`. An exact command replay returns the
original receipt. Later pickup of either copy produces no new notice. Current
desktop enrollments qualify live effects on their machine's dispatch pass.

When Codex or Claude reports `result.kind: "refused"` for an admitted desktop
delivery, the primary keeps the original inbox copy available for pickup.
In the same transaction it queues one Checklist system note to the original
sender with `reason: "route_refused"` and the same `delivery_notice` fields.
The sender can receive it on an eligible native route or read it through scoped
MCP pickup.
Repeated results and refusals of another copy of the same message add no
notice. Timeouts, uncertain writes, successful results and system notes
produce no notice. When an older send lacks the saved sender authority, or
the original sender generation, grant or scoped inbox is no longer current,
the primary records the reason privately on the refusal result.

`delivery_host_status` and the signed owner `connection_revoke` and
`connection_allow` commands address the exact `project_id`, `task_id`,
`session_id`, `installation`, decimal-string `authorization_generation`
and `expected_revision`. An unconfigured desktop binding reports
`desktop_host_binding` as the missing capability. A configured address with
no qualified current observation reports `readiness: "unknown"` and
`current_host_readiness` as the missing capability. A matching prior host
effect can appear as a redacted `last_host_observation`.

Revoke fences the old generation and reports released and pending attempt
IDs. Source execution or unresolved child work can leave an attempt pending.
Allow requires the pending work to be settled and returns
`reconnect_pending`. A fresh verified native bootstrap supplies the next
credentials. The reply identifies the address and revision for the owner's
next observation.

Owner delivery issue and resolution events can include a redacted
`delivery` address with `project_id`, `task_id`, `message_id`,
`delivery_id`, `recipient_authorization_generation` and `issue_state`.
A fence or resolution addresses the original delivery generation.
Acknowledgment retains its separate recipient receipt.

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| Agents groups and received | `GET /v1/agents`; `GET /v1/agents/{session_id}/received`. Owner-device-only, 6B registrar. | App |
| Grouped Agents roster | `GET /v1/agents/roster`. Owner-device only. | App |
| Agent session overview | `GET /v1/agents/{session_id}/overview`. Owner-device only. | App |
| `connection_allow` | `POST /v1/commands/connection_allow` | App |
| `connection_revoke` | `POST /v1/commands/connection_revoke` | App |
| `delivery_host_status` | `GET /v1/queries/delivery_host_status`. Scoped owner readiness observation. | App |
| `delivery_pending` | Machine host leases exact job via `POST /v1/host/deliveries/lease`. | Host |
| `delivery_record` | Machine host records leased outcome via `POST /v1/host/deliveries/{delivery_id}/result`. | Host |
| `native_reply_record` | Machine host submits verified native reply evidence via `POST /v1/host/observations`. | Host |
| `tool_catalog` | MCP `tools/list`. No agent command route. | Shim IPC |
| `profile_create`, `profile_edit`, `profile_archive` | Drop profile administration. The cancelled named profile system has no active route; keep historical attribution. | Retained handler |
| `group_edit` | Handler alias. Use `epic_edit` or `triage_edit`; a group cannot change its kind. | Retained handler |
| `agent_message_send` | Omitted from MCP discovery (`TOOL_UNAVAILABLE` on direct call) and removed from known agent capabilities; historical `POST /v1/commands/agent_message_send` stays disabled (not routed on public listener; fail-closed refusal, zero writes). Workers use `message_send` with exact session references or `mention_target`. | Catalog |
| `agent_resolve` | Omitted from MCP discovery (`TOOL_UNAVAILABLE` on direct call) and not a known agent capability; historical `GET /v1/queries/agent_resolve` preserves scoped `not_found`/refusal only and creates no routing target. Workers use `session_list`. | Catalog |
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
| `human_request_answer` | `POST /v1/commands/human_request_answer`. A file answer carries `files: [{file_request_id, object_refs: [{object_id, object_version, sha256}]}]` with exact published owner uploads on the request ticket. Questions that set `optional_explanation: true` accept a separate `explanation` on that file-answer entry. `partial: true` keeps the request pending. | App |
| `human_request_cancel` | `POST /v1/commands/human_request_cancel` | Catalog, App |
| `human_request_create` | `POST /v1/commands/human_request_create` | Catalog |
| `human_request_edit` | Docs alias; use human_request_revise. |  |
| `human_request_get` | `GET /v1/projects/{project_id}/requests/{request_id}` | App |
| `human_request_revise` | `POST /v1/commands/human_request_revise` | Catalog |
| `human_request_snooze` | `POST /v1/commands/human_request_snooze` | Catalog, App |
| `message_ack` | `POST /v1/commands/message_ack` | Catalog |
| `message_delivery_list` | `GET /v1/projects/{project_id}/messages/{message_id}/deliveries` | Catalog, App |
| `message_mentions_prepare` | `POST /v1/commands/message_mentions_prepare`. Validate the exact comment and scoped UTF-8 selections. A resolved plan binds the sender, body, reply and live targets for five minutes. Pass its `mention_target` to `message_send` with the same comment. | Catalog, App |
| `message_send` | `POST /v1/commands/message_send`. Worker MCP keeps its existing arguments. The Agents composer uses the signed owner form above. | Catalog, App |
| `operation_get` | `GET /v1/operations/{operation_id}` | Catalog, App |
| `operation_wait` | `GET /v1/operations/{operation_id}/wait` | Catalog |
| `orchestrator_designation_apply_answer` | `POST /v1/commands/orchestrator_designation_apply_answer` | Catalog |
| `service_info` | `GET /v1/service` | Catalog, App |
| `session_attach_task` | `POST /v1/commands/session_attach_task`. Attach the enrolled worker's own conversation to an exact open ticket. | Catalog |
| `session_inbox` | `GET /v1/projects/{project_id}/inbox` or `GET /v1/queries/session_inbox` for current eligible projects | Catalog |
| `session_list` | `GET /v1/projects/{project_id}/sessions` or `GET /v1/queries/session_list` | Catalog, App |
| `session_register` | Use POST /v1/auth/agents/enroll. A signed host proof is required; the MCP compatibility input never supplies authority. Resolve binding first and retain the registration reply. | Catalog |
| `session_update` | `POST /v1/commands/session_update`. Optional `roles` records the calling agent's statements. | Catalog |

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
| `attachment_read` | POST /v1/commands/attachment_read for an authorized original or preview lease, or GET /v1/queries/attachment_read for metadata. Each lease names its actual `representation` and exact `object_version`. An optional `object_version` in the lease request selects a retained version of the scoped attachment. A preview fallback declares `representation: "original"`. Managed originals and previews accept paired `offset,length` with a maximum of 8 MiB per agent lease. | Catalog, App |
| `attachment_read_release` | `POST /v1/commands/attachment_read_release`. An agent with `attachment_read` can close its own hold. The API checks the hold owner and current project grant. | Catalog, App |
| `attachment_reference_save` | `POST /v1/commands/attachment_reference_save`. Signed capture or relink of an exact workspace reference. | App |
| `attachment_update` | `POST /v1/commands/attachment_update` | Catalog, App |
| `backup_attention_dismiss` | `POST /v1/commands/backup_attention_dismiss`. The trusted owner signs the exact current `failure_id` at installation scope. The backup record and its failure outcome remain available in Storage. | App |
| `backup_create` | `POST /v1/commands/backup_create`. The optional `qualification_name` labels the verified receipt and backup history. | Catalog, App |
| `backup_incomplete_preview` | POST /v1/commands/backup_incomplete_preview. Admits a scoped preview of indexed backup generations. Unrecorded capture spools are listed as kept. | Catalog |
| `backup_incomplete_retire` | `POST /v1/commands/backup_incomplete_retire` | Catalog |
| `backup_pin` | `POST /v1/commands/backup_pin`. Historical upgrade protection can be retired only under the backup lock, while the row is historical and is outside newest verified protection. | Catalog, App |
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
| `import_commit` | `POST /v1/commands/import_commit` with the scoped staged upload. The verified broker accepts a workspace file path and stages it before calling this route. | Catalog |
| `import_preview` | POST /v1/commands/import_preview. Preview over staged opaque upload. The verified broker accepts a workspace file path and stages it before calling this route. | Catalog |
| `import_receipt_get` | `GET /v1/queries/import_receipt_get` | Catalog |
| `import_rollback` | `POST /v1/commands/import_rollback` | Catalog. The positive `expected_revision` is the import receipt's `revision` from `import_receipt_get`. |
| `restore_create` | `POST /v1/commands/restore_create`. Signed owner request over `backup_id` and the preview's `manifest_sha256`. | App |
| `restore_preview` | `POST /v1/commands/restore_preview`. Signed owner request over `backup_id`. | App |
| `source_execution_get` | `GET /v1/queries/source_execution_get` | Catalog |
| `source_execution_reveal` | `POST /v1/commands/source_execution_reveal`. Signed owner and machine proof for the exact retained execution. | App |
| `source_review_execute` | Drop execution. Retired Swift executor. Keep historical source evidence and receipts. | Catalog |
| `storage_missing_list` | `GET /v1/queries/storage_missing_list` | Catalog |
| `storage_missing_settle` | `POST /v1/commands/storage_missing_settle` | Catalog, App |
| `storage_status` | `GET /v1/queries/storage_status`. Scoped to the installation's owner device. | App |

`storage_status` retains `latest`, which can be an incomplete backup. It
also reports the newest available verified generation as
`last_verified_backup`. `last_verified_rehearsal` is present for a successful
owner-signed restore preview verified in the current incarnation. `managed_bytes`
sums the sizes of available managed versions, including retained versions.
`retained_bytes` sums the logical sizes of available verified backup generations
when all those sizes are known. These counts exclude recovery-storage overhead
and can count the same source bytes in multiple generations.
The shipping worker processes explicit captures and automatic retention.
`automatic_backup` reports `status: "unobserved"` and
`reason: "capture_scheduler_unobserved"` when current automatic capture
scheduling has no qualified producer. The next capture time is unavailable.
Rehearsal includes the retained `backup_id` and `verified_at`.

A failed capture can return `project_id`, `task_id`, `request_id` and
`note_id` under `latest`. The failure must identify the exact pinned managed
object confirmed missing by the storage service. Every included address
requires the owner's live project grant and an exact visible relation.
`backup_attention_changed` invalidates the owner projection without sending
the paths or addressing details.

Backup prune and incomplete previews include `upgrade_protection` as
`current`, `prepared`, `historical`, or null. That value participates in the
preview digest. Retiring historical protection removes only the protection
and owner pin. Retirement of backup bytes still requires a new matching
prune preview. The newest verified backup and current or prepared protection
are refused even if an earlier view offered the action.

Incomplete retirement also requires a canonical managed generation and exact
recovery-manifest locator. The digest-bound plan reports eligibility only
for those tracked entries. The worker rechecks protection at retirement.

An owner can use `storage_missing_list` with `project_id` and
`include_global=true` to inspect tracked historical import-catalog entries.
A signed `storage_missing_settle` supplies that project, `family`,
`record_id`, `relative_path` and `expected_revision`. The service checks
the verified import locator, current protection and exact current revision.
A positive absence check is required. The catalog remains in history with its
original identity and a loss receipt.

`POST /v1/projects/{project_id}/uploads/{upload_id}/reissue` accepts a bearer
and `{reservation_command_id,object_version,sha256}`. The successful original
reservation must belong to this caller and address this project and upload.
The transfer uses the same managed object version, digest, staging key and
reservation deadline. The upload must still be reserved, unused and within
its grant and ticket fences. The fresh PUT handle is transient.

For an initial or reissued PUT handle, and for the GET handle of an
`attachment_read` lease, the service waits for the shared reference fence
before locking the ticket or object. Every transfer grant insert takes that
fence in a statement trigger. A retention lock timeout
allows another wait for the same reservation, up to five 1.5-second lock
waits. The eight-second setup budget includes pool checkout and the current
authority check after the fence is acquired.
If the initial reservation receipt still cannot be projected, the broker
returns `RECEIPT_UNAVAILABLE` with the original server envelope in
`error.details.reservation_receipt`. Its command ID identifies the upload
reservation. The enclosing attachment command has yet to be sent.
If an `attachment_read` lease is stored but its GET handle cannot be signed,
the command never reports `succeeded`. A transient store, backend or fence
failure reports `RECEIPT_UNAVAILABLE`; MCP adds `command_outcome: "unknown"`
and `details` with `replayable: true`, `receipt_stored: true`, the `cause`
code and `read_hold_id`. The HTTP route returns the bounded unavailable-receipt
envelope with the same `details`. Both also carry `reason`, `retryable` and
`next_step` (CL-622). A replay with the same command ID signs a fresh
handle for the same stored lease and creates no second lease. A lease for
part of an object hashes its range for `chunk_sha256` before the GET grant
transaction, so a failed range read commits no grant and the replay leaves
exactly one grant on the hold. A permanent
failure is a terminal refusal with its own code, `command_outcome: "rejected"`
and `replayable: false`. A lease returned without a handle carries
`transfer_unavailable.reason`.

| `ticket_cleanup_preview` | Drop. Retired lifecycle command. Use ticket_cleanup_receipts for pass history and the clear schedule resource. |  |
| `ticket_cleanup_receipts` | `GET /v1/queries/ticket_cleanup_receipts` | Catalog, App |

### Isolated CLI host adapter

The CLI adapters use the existing machine and agent enrollment endpoints.
For workspace scope `claude_cli` or `codex_cli`, agent challenge, enrollment
and agent refresh require the matching provider, a canonical nonzero session
UUID and a root conversation. The trusted machine checks the local provider
and OS evidence before signing the existing binding. No provider registry or
process diagnostic is sent to the API. Scoped machine approvals, signature,
single-use challenge, 60 s expiry and canonical-session fencing remain with
the existing identity service.

Verified sessions use the existing MCP tool catalog, claim and submit routes.
Native hosting adds no public observation, hook or model launch endpoint.
See the [isolated broker contract](auth.md#isolated-linux-cli-broker).

### Native delivery hints and results

`GET /v1/host/deliveries/hints` is a machine-bearer SSE stream. The initial
`ready` event contains an opaque cursor. Only committed delivery events
for a current recipient on that machine can emit a `delivery` frame. Desktop
frames contain `recipient_session_id` and `message_id`. Frames for
`claude_container`, `codex_container` and `gemini_container` also contain a
`wake` object with `delivery_id` (UUID), `recipient_generation` (integer),
`created_at` (the note's RFC 3339 UTC timestamp) and `ticket_key` (the ticket's
display key or `null`). When a container host sends the opt-in header
`checklist-hint-wake-context: 1` (duplicate or invalid values return `400`),
container `wake` objects also include a sanitized, bounded `context` object
(`project_name`, `subject_kind`, `subject_key`, `subject_title`, `notice_kind`,
`origin`, `author_display`, `recipient_role`, `recipient_label`, `body_excerpt`
and `body_truncated`); hosts without that header continue receiving only the
legacy four-field `wake` object for rolling-upgrade compatibility, and desktop
frames never include `wake`. Container hosts use an 8,192-byte SSE frame bound
when opting into `wake.context` (desktop streams keep 1,024 bytes).
The stream keeps the one-hour note filter. Send the last processed
event ID as `Last-Event-ID` on reconnect. Invalid or stale cursors return 409.
Start at the current event head when no cursor is supplied. Earlier deliveries
remain available through pickup. Transport keepalives carry no delivery data.

`POST /v1/host/deliveries/hints` takes those two IDs when the machine cannot
find a live local registration. Recheck the recipient's exact delivery grant
under the project work lock. The copy remains queued and unacknowledged.
An eligible agent sender gets the existing one-per-message pickup notice.
An empty 204 response records no provider effect.

Post a container outcome to `POST /v1/host/deliveries/{delivery_id}/result`
with `recipient_session_id`, `recipient_generation` and `container_result`.
Use `{"kind":"relayed"}` when T3 accepts the pointer or
`{"kind":"refused","reason":"no_host_route"}` for a refusal. `reason` is a
fixed code. `t3_command` and `t3_timeout` mean the host did not confirm acceptance.
`already_picked_up` means a read or acknowledgment arrived during preflight
and the host sent no pointer.
The machine bearer must own the delivery's current container enrollment and
its project and workspace grants. Claude container hosts can record `relayed`.
If accepted, the response has `data.recorded=true` and `data.route_receipt`.
Replaying the current result adds no event. A refusal cannot replace a recorded
`relayed` result. `message_delivery_list` shows the route receipt as
`route=t3_thread_send` and `result=relayed` or `result=refused` with a reason.
Recording the route receipt leaves the delivery state and acknowledgment intact.

### Mac desktop delivery and closure

For a native hint, `lease.action=claim_hint` also takes the exact `message_id`.
All ordinary lease and effect checks still apply. An enrolled loaded Codex host
may use `lease.action=activate` to establish the store activation time without
claiming a note. The root supervisor dispatches only to an observed loaded
app thread. Unloaded activation of the GUI still needs a qualified nonroot route.


The three machine routes take the existing machine access token. Each request
has a `target` containing `project_id`, `session_id`, `recipient_generation`
(positive integer), `installation`, the native `conversation` UUID and
`provider` (`codex` or `claude`). Resolve the active recipient, exact Mac
broker enrollment and project/workspace grants on the primary. Use the
`codex_desktop` and `claude_desktop` binding scopes. The desktop routes
serve root conversations. Scoped children use Checklist pickup.
The [private Mac broker](auth.md#mac-broker-control) enters these routes on
the supervisor's dispatch and lifecycle triggers.

| Request | Receipt |
|---|---|
| `POST /v1/host/deliveries/lease`, `lease.action=claim` | One eligible queued delivery and a 30 s lease, or null. The first verified Codex dispatch pass records the activation time once per store. |
| Same path, `lease.action=admit` with `delivery_id` and `lease` | One exact effect intent and the current `reply_allowed` value for Claude. Recheck current authority, the lease and the note. Save the unknown effect before the local provider call. A lost permit reply leaves the effect for reconciliation. |
| Same path, `lease.action=release` with `delivery_id` and `lease` | Release an unadmitted lease. Another pass can retry after 30 s. |
| `POST /v1/host/deliveries/{delivery_id}/result`, `effect` with `lease`, `intent` and tagged `result` | Exact outcome. Codex uses `provider_accepted` with optional `item_id`. Claude uses `transport_written`. Either uses `refused` for proved no-effect and `uncertain` when the effect may have happened. Exact result replay is safe. |
| `POST /v1/host/observations` with tagged `observation` | An exact Codex item observation, open evidence or [ticket handoff result](#codex-ticket-handoff), an exact Claude status or reply, or a closure observation. |

On the verified conversation channel, `attachment_add` accepts a path or a
`source.kind=workspace_file` path. Brokers advertising
[`source.kind=report_text`](../mcp-contract.md#managed-report-text) also accept
a bounded literal report for managed upload. The HTTP command receives the
ordinary staged reference. `project_icon_import` accepts a path to a still PNG, JPEG or WebP up to 5 MiB and 2,048 pixels per edge.
Before decoding, the server reserves memory from a shared 48 MiB arena. The JPEG charge includes component sampling buffers and any retained coefficient planes. The WebP charge includes prefix tables, color caches and compressed alpha.
A JPEG or WebP charge that exceeds the arena returns `FILE_TOO_LARGE`. A charge that fits but is temporarily unavailable returns `OBJECT_WORK_BUSY`.
The signed Mac supervisor supplies the canonical enrolled workspace path on
the private control channel. The host checks its directory fingerprint against
the binding.
The Linux broker uses its existing launch-proved path. Both use the scoped
upload edge, forward the staged reference, and use the ordinary command and
operation receipts. See [local file staging](objects.md#local-file-staging).

The Codex route checks the original note time again at admission. Eligible notes
are at most 1 hour old, created at or after activation, and at most 60 s ahead
of the primary. Work-health requests use MCP pickup. The Mac broker requires
a recent, unarchived `source=vscode` thread. Every queue and open dispatch
rechecks the signature and exact registered PID and start time. Check that the
provider queue is empty and repeat the holder scan before invoking the approved
executable. An unrecognized queue schema or queue sidecars without the main
file leave the queue unreadable. A non-app Codex with the thread or
`--last` in its argv, an exec rollout holder, another rollout holder or an
unreadable Codex process refuses the route. The prompt includes the original
note time. The provider can keep that queue item past the note age limit.

After an accepted Codex item, `codex_queue` binds `delivery_id`, `intent` and
`item_id` to a bounded observation. The host checks over 20 s at 5 s intervals.
Removal alone supplies no recipient receipt. Observed removal with an exec
holder leaves the recipient effect uncertain. `codex_reserve_open` binds the
same item after the wait and reserves one attempt per thread in 300 s. The
Mac host must still prove that the same item is pending under the host that
accepted it, the thread is unloaded, and its rollout is quiet for at least
30 s. Launch exit is recorded with `codex_open_result`. An unknown process
or queue observation keeps pickup. No observation continues after this
delivery's bounded continuation.

Claude uses the broker's restricted `prompting` peer class. `claude_status`
takes the `delivery_id`, `intent`, exact `original_message_id` from
`orig_msg_id` and one of `held`, `refused` or `expired`. Limit status
correlation to 300 s from admission. `claude_reply` uses the same exact
references and a body. The broker pins the enrolled socket path, device and
inode and verifies the connected kernel peer. It registers correlation before
the socket write and keeps early observations until the exact result is
durable. On a later pass the broker can replay a lost result with the original
lease and intent without writing to the peer again. Each changed host status
records its own `host_status_at`.
The server offers and accepts the original one-reply allowance only while the
recipient has ordinary `message_send` write authority. A different message,
peer, lease, generation or revoked grant cannot consume it. Codex replies use
the ordinary Checklist message command. Only an explicit acknowledgment by the intended recipient records
Received. Host acceptance, a socket write, hold, item removal, pickup and
reply leave acknowledgment separate.

A `closure` observation supplies separate process and provider registry
witnesses for the exact enrollment. Both must independently show the original
identity gone or replaced. Claude registry replacement requires a valid PID,
a non-nil session UUID and an absolute working directory. Codex desktop has a
shared host and returns `unknown`, as does incomplete or contradictory Claude
evidence. A confirmed closure fences the old generation and
uses the work-authority release path. It does not complete, review or
acknowledge work.

### Codex ticket handoff

`codex_thread_start` takes the exact `project_id` and `task_id` and uses
ordinary worker command admission. A verified Codex desktop root gets
`state=prepared`, `started=false`, an opaque `attempt_id` and a
`host_request` naming `codex_app.create_thread` and supplying the ticket
prompt only when its broker attests `codex_handoff_report` and the current
workspace, machine and session grants permit it. The caller uses its own
Codex host tool in its enrolled workspace.
The broker resolves the workspace locally. The response has no local path.
Call the host tool once for the prepared attempt. A replay of the same
command recovers its preparation. A fresh command receives
`CODEX_HANDOFF_PENDING` while that ticket has an unresolved preparation.
An enrolled worker without the qualified reporter receives `unavailable`
with the composer fallback. The service writes no native preparation for it.

The trusted desktop broker posts to `/v1/host/observations` with the existing
enrolled desktop `target` and one of these forms.

| `observation.kind` | Additional fields | Target |
|---|---|---|
| `codex_handoff_start` | `task_id`, `attempt_id`, and `outcome`. Use `{"state":"created","thread_id":"<host UUID>"}`, or an outcome containing only `state` set to `unavailable`, `refused` or `failed`. | The exact initiating root and generation. |
| `codex_handoff_owner_send` | `task_id` and the original `preparation_id`. | The new root and generation attested for the exact owner Send and the preparation's workspace grant and revision. The target's `conversation` is the host-returned UUID. |

A confirmed `created` result returns `state=host_created`, `started=true`,
the host UUID and `attachment_state=pending_self_attach`. It records the
same UUID in ticket history. A confirmed `unavailable`, `refused` or `failed`
result returns its exact state, `started=false` and
`fallback={kind:"composer_owner_send",owner_send_required:true}`.
An ambiguous or missing host reply keeps the attempt unresolved. Exact
observation retries return the original receipt while the target still
authenticates. A conflicting start result is refused.

The new conversation enrolls with its own binding and calls
`session_attach_task` using exact `project_id` and `task_id`. The server
derives the session and generation from that worker's credential. The
`task_session` context link is idempotent for a ticket, session and
authorization generation. It returns `state=linked`, `purpose=context`,
`claim_acquired=false` and `assignment_changed=false`. Creation, fallback
and attachment leave work authority unchanged. Closing a ticket before
attachment prevents a new context link.

The exact ticket read exposes `codex_handoff` only for the current eligible
fallback attempt on an open ticket. It contains `state`, the bytewise
`attempt_id` and a nullable `owner_send_receipt`. To prepare the draft, the
app signs `task_handoff_prepare` using the normal owner proof and original
command ID. The request takes `project_id`, `task_id`, `expected_revision`,
`provider="codex"` and `attempt_id`. Preparation checks the current open
ticket and fallback attempt and binds the intended Codex workspace grant and
its revision. A desktop fallback uses the initiating root's verified workspace.
A fallback from outside Codex Desktop uses the project's sole approved Codex
Desktop workspace with inbox access. With zero or several eligible workspaces,
or a stale initiating workspace, preparation returns
`CODEX_HANDOFF_WORKSPACE_UNAVAILABLE`. The receipt data contains `project_id`,
`task_id`, `revision`, `key`, `provider`, `attempt_id`,
`owner_send_required=true`, `started=false`, `claim_acquired=false`
and `assignment_changed=false`. Its `command_id` identifies the preparation.
Preparation leaves the ticket representation and revision unchanged.

An authenticated owner Send observation adds `owner_send_receipt` with
`state=sent`, `project_id`, `task_id`, `attempt_id`, `preparation_id`,
a distinct `receipt_id` and the observed `thread_id`. The preparation must
still match the open ticket's revision, key and current eligible attempt at
publication. An older opened draft can still reach Codex. Its observation
fails if the preparation has gone stale or the verified new root belongs to
a different workspace grant or revision. An independently enrolled worker
can still attach to the current open ticket through the ordinary context
command. Receipt publication writes a ticket invalidation event and changes
the strong ticket ETag at the same ticket revision. Preparation, opening a
composer and ordinary attachment provide no Send evidence.

### T3 Code host adapter

6B uses the approved machine broker and T3's CLI in the running `t3code`
container. Host commands use an argument vector and stdin for message text.
Targets come from the verified
project and native bindings. An agent never gets the CLI's administration
context or container control socket. See [host identity](auth.md#machines-and-sessions).

On Nalgrove, installed `t3 v0.1.14-nightly.20261201.5580` has these CLI
arguments and fields. Use non-waiting send when relay qualifies.

| Host call | Result fields used |
|---|---|
| `t3 thread show --json --messages 0 <thread>` | `thread`, `messages`, `error`. Use `thread.threadId`, `thread.projectId`, `thread.providerInstanceId`, `thread.status`, nullable `thread.activeRunId` and optional `thread.link` only as scoped evidence. |
| `t3 thread send --json <thread> -` | `threadId`, `messageId`, `runId`, `status`, `delivery`. Count only a matching, qualified `started` or `queued` result as a relay handoff. |

**Start in T3** is off for this release under [plan item 16](plan.md).
The stock T3 CLI sends the first prompt before returning a thread ID.
The owner-only `POST /v1/commands/t3_thread_start` returns HTTP 409 with
`T3_START_UNAVAILABLE` before owner command admission. The request creates no
proof receipt, command journal entry, operation, job, lease or prompt permit.
The T3 lease branch returns an empty job list. A retained lease cannot
authorize a launch or be renewed by a launch result. The exact owner ticket
read returns no start preview (`data.task.t3.start_preview` is absent or null).

**Open in T3** is off for this release under [plan item 16](plan.md).
The exact owner ticket read returns no thread link for any ticket
(`data.task.t3.verified_thread` is absent or null), including when a retained
launch-derived `t3_verified_thread` receipt exists. The read can still return
the approved T3 site origin as `data.task.t3.approved_origin`.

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
| `codex_thread_start` | `POST /v1/commands/codex_thread_start`. Exact scoped [native handoff](#codex-ticket-handoff). | Catalog |
| T3 thread start | `POST /v1/commands/t3_thread_start`. Returns `T3_START_UNAVAILABLE` in this release. | App |
| `direction_waive` | `POST /v1/commands/direction_waive` | Catalog |
| `finding_severity_set` | `POST /v1/commands/finding_severity_set` | Catalog |
| `finding_waive` | `POST /v1/commands/finding_waive` | Catalog, App |
| `release_set_complete` | `POST /v1/commands/release_set_complete` | Catalog |
| `review_batch_inputs` | `GET /v1/queries/review_batch_inputs` | Catalog |
| `review_context` | `GET /v1/projects/{project_id}/review-requests/{review_request_id}/context`. The MCP call requires `task_id,review_request_id,target_manifest_id,gate` and names missing or invalid selectors in `details.field`. | Catalog |
| `review_draft_save` | `POST /v1/commands/review_draft_save` | Catalog |
| `review_draft_submit` | `POST /v1/commands/review_draft_submit` | Catalog |
| `review_evidence_add` | `POST /v1/commands/review_evidence_add` | Catalog |
| `review_prepare` | `POST /v1/commands/review_prepare`. Exact scoped review context and copy instruction. | Catalog, App |
| `review_record` | `POST /v1/commands/review_record` | Catalog |
| `review_request` | `POST /v1/commands/review_request` | Catalog, App |
| `work_checkpoint` | `POST /v1/commands/work_checkpoint` | Catalog, App |
| `work_child_accept` | `POST /v1/commands/work_child_accept` | Catalog |
| `work_claim` | `POST /v1/commands/work_claim` | Catalog, App |
| `work_claim_recover` | `POST /v1/commands/work_claim_recover`. Rotate the credential of the current owner claim from its original signed receipt. | App |
| `work_delegate` | `POST /v1/commands/work_delegate` | Catalog |
| `work_handoff` | `POST /v1/commands/work_handoff` with `action=withdraw`, `offer_id`, `expected_revision` and `reason` | Catalog |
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

Batch completion prepares source archive holds only for accepted members that
are eligible to complete. A stale archive blocks its own member. Healthy
siblings can complete independently under the batch policy.

#### Machine source evidence

The native broker captures the enrolled Git worktree for a live, top-level
implementation claim. The archive contains tracked files and deletions, nonignored
untracked files, and explicitly selected additional paths. It excludes the Git
object database. The broker requires `task_get`, `attachment_add` and `work_submit`
access. For `task_id`, use the internal ID from the claim or the exact ticket key
in `project_id`. Before admission the broker verifies the project and selector
against the scoped ticket read. It pins the returned internal ID for upload,
signature and further reads. An exact replay uses the original selector.
`attempt_id` must be a canonical nonzero UUID. Both revisions must be positive
integers. A different active attempt gives `STALE_CLAIM`.

`include_paths` is optional (CL-994). When omitted, capture archives the whole
working tree. When supplied, pass a non-empty array of 1–1,000 workspace-relative
file or directory paths (same lexical rules as `additional_paths`; matched with
Git `--literal-pathspecs` so wildcards are never expanded) for a bounded scoped
capture inside a large shared repository. Scoped capture preserves exact
`base_revision`, `index_sha256`, new/changed/deleted files, executable bits,
symlink/path safety (including internal symlink targets up to 32 hops), and
automatically captures every project instruction file (`AGENTS.md`, `CLAUDE.md`,
and `docs/agents/*.md` at any depth) alongside an explicit `relevance` record
(`mode: "scoped"`, sorted `include_paths`, `captured_file_count`, and
`excluded_unrelated_edits` with `tracked_changed_count`, `untracked_count`,
`total_count`, up to 50 sorted `sample_paths`, and `sample_truncated`). Unmatched
`include_paths` return `INVALID_INPUT` (`details.field: "include_paths"`).

`additional_paths` is optional. Supply an array of individual files under the
enrolled workspace, for example `["src/generated/version.rs"]`. Each path must
be 1–1,024 UTF-8 bytes, relative to that root, with forward slashes and no empty,
`.`, `..` or `.git` components, backslashes, colons or control characters.
The helper checks filesystem confinement, verifies limits before writing archive
bytes, streams each captured file once, and rechecks `HEAD`, `.git/index`,
captured file/symlink observations (re-hashing racily-fresh entries), and the
whole or scoped untracked set so concurrent edits to captured paths fail with
`SOURCE_CHANGED` while concurrent unrelated edits outside `include_paths` do not
invalidate a scoped capture.
A malformed selection or a missing or unsupported explicit file gives
`INVALID_INPUT` with `details.field` and `details.expected`. Input values stay
out of the diagnostic. The broker uses the normal ticket-scoped upload reservation and
commit with `kind=source_capture` and a new object series. A `source_capture` object may be up to 1 GiB (1,073,741,824 bytes) and the capture up to 50,000 files; every other object kind keeps its own limit (500 MiB, project icons 5 MiB). Any limit violation (`archive_bytes`, `file_count`, `tracked_files_count`, `untracked_files_count`, `additional_paths_count`, `include_paths_count`, `git_index_bytes` 24 MiB, `git_stdout_bytes` 24 MiB, `git_stderr_bytes` 64 KiB, `instruction_refs_bytes` 32 KiB, or `scope_metadata_bytes` 24 KiB) fails before upload with `SOURCE_LIMIT_EXCEEDED`, `write_outcome: "rejected_before_execution"`, zero partial writes, and structured `details` (`dimension`, `unit`, `measured`, `limit`, optional `measured_at_least` and `git_command`, and `next_action`); a larger reservation or registration is refused. The archive bytes
move only through the object transfer edge. The broker then sends
`POST /v1/commands/source_capture_register` with an agent bearer, command
admission and the machine's signature. This command uses the worker's
`work_submit` capability. The public MCP tool catalog does not accept signed
registration packets or local source paths.

The signed `report` includes `task_id`, `attempt_id`, `ticket_revision`,
`attempt_revision`, `workspace_id`, `root_fingerprint`, `object_id`,
`object_version` and `capture`. The last field contains `bytes`,
`archive_sha256`, `sha256`, `base_revision`, `index_sha256`, `git_path`,
`git_version`, `instruction_refs`, and (for scoped captures) `relevance`.
`base_revision` is null for an unborn
repository. The archive SHA-256 covers the uploaded bytes. The source SHA-256
covers the canonical catalog and its file hashes (plus `scope` when scoped). A receipt returns
`capture_id`, `sha256`, `archive_attachment_id`, `archive_object_version`,
`archive_sha256`, and (when scoped) `relevance`, which `review_context` exposes
as `source_relevance`. A replay of the same admitted command returns its
receipt. If the capture is still running near the MCP cutoff, the broker returns
`command_outcome:"accepted"` with the registration ID as both `command_id` and
`operation_id`. The broker continues staging, upload, publication and registration
for up to four minutes. Read it with `operation_get` or `operation_wait` on the
same broker channel, using the original project ID. The broker checks current
server scope before returning a state, including after a wait. A wait timeout
leaves the capture running. The PUT uses the time left in the capture budget.
A closed channel cancels further broker requests and releases its container-host
slot. The host bounds and reaps any helper that already started. After
registration reaches the server, its command receipt is available through the
server.

If the broker has a successful registration but the scoped command receipt
is temporarily unavailable, it checks ticket access again before returning
`command_outcome:"accepted"` and `waiting_reason:"receipt_unavailable"`.
Use the same broker's `operation_wait` with the returned ID. While verification
is pending, a wait reports `wait.finished:false`. The broker keeps the result
private until the current server receipt confirms the same command and data.
This read does not repeat the upload or registration. Access denial, missing
receipts and mismatches cannot release cached evidence. The broker defers an
explicit `RECEIPT_UNAVAILABLE` only when `details.retryable` is true. Otherwise
it returns the refusal with its recovery guidance and no cached evidence.

If `work_source_capture` reports an unknown outcome or an in-flight transfer,
repeat the original selection on the same broker channel.
Set `params._meta["checklist/command-id"]` to the returned registration ID.
Once the broker starts the PUT, it keeps the upload and registration admissions
for up to five minutes. On replay, the upload commit checks the stored object
and any prior publication. The broker sends no second PUT.
If the channel closes after storage receives the archive and before commit
admission, run a fresh capture with the same selection. At quota, the reservation
can return the same upload with `staged_recovery: true` and no transfer grant.
Recovery requires the same bytes, name, ticket revision and current upload
authority. The normal commit still verifies the staged bytes before publication.
If the project remains full, the reservation returns HTTP 409 with
`UPLOAD_QUOTA_EXCEEDED` and details `pending_uploads`, `pending_bytes`,
`limit_bytes` and `requested_bytes`. The broker surfaces the code to the caller.
If the broker already sent the signed registration, it replays the exact signed body.
The service checks for a receipt before it verifies proof expiry. If it records
a terminal proof refusal, the broker returns `SOURCE_CAPTURE_RESTART_REQUIRED`.
Run a fresh capture without the old command ID. A new signature would change
the request digest for the old ID. After replay expires, check the command receipt
with `GET /v1/commands/{command_id}?project_id={project_id}`. An unknown outcome
does not establish whether the capture failed.
A different attempt, changed revisions, missing publication, wrong version or
digest, or invalid machine proof cannot publish evidence.
Registration takes the project work fence before authority and command locks.
It checks the active attempt and ticket revisions again under that fence.

The session's workspace grant must have scope `codex_cli` or `codex_container`
for provider `codex`, or `claude_cli` or `claude_container` for provider
`claude`. Any other scope or a provider mismatch gives `STALE_CLAIM`. The
machine signature is checked the same way for each scope. The stored capture
record adds `binding_scope` (the grant's scope) and `proof_level` from
`checklist.native_proof_level`: `isolated` for a `_cli` scope and
`container_host` for a `_container` scope. Both fields travel into the
submitted manifest's `evidence.source_capture` and review context. The native
Linux broker and the container host can offer `work_source_capture`. The host
requires its unit capabilities, Landlock ABI 3 or later, and trusted `/usr/bin/git`.
The container host holds one source archive slot and two staged file slots at
a time across all channels. Each slot lasts until its file closes. Attachment
files are capped at 500 MiB and project icons at 5 MiB. A full set of slots
returns `SOURCE_CAPTURE_IN_PROGRESS`. A source helper that aborts without a
report returns `SOURCE_CAPTURE_HELPER_ABORTED`. Git reports its own failure
through the existing capture error codes.

Submit with `evidence_manifest: {kind:"source",source_capture:{capture_id,sha256}}`.
You can omit `acceptance_revision` when you supply the current
`expected_revision` from `task_context` and the verified source upload records
that same ticket revision. If the ticket revision has changed, read
`task_context` and supply its current `acceptance_revision`. The source capture
must match that acceptance revision in either form. If acceptance has changed
since capture, the service returns `EVIDENCE_STALE` with reason
`acceptance_changed`. Take a fresh capture. New `EVIDENCE_STALE` responses
include a reason, scoped expected and actual values, and the next step.
The service resolves the capture on the submitting attempt and includes the
verified record in the immutable target manifest. Review context gives the
same source fingerprint, the exact archive attachment/version and captured
instruction link chains. Use `attachment_read` with that version to inspect
the archive. A source assessment reference uses `{source_capture_id,sha256}`.
The service verifies the exact archive's length and SHA-256 in the backend
before the target transaction. The loader checks the same locator, revisions
and active hold under the workflow fence. A different fingerprint, a missing
original or a failed byte verification yields `EVIDENCE_STALE`.
The existing claim, acceptance, directions, independent review and completion
rules apply. The server evaluates the preserved target and has no access to
current files on the machine.


Verified broker re-enrollment carries a conversation's active attempts for its
enrolled workspace into the new authorization generation when the machine
generation, signed binding, workspace revision and machine grant generation
match. The same attempt ID and claim token work with the new connection
credential. Reservations and pending policy belong to that attempt. Each
command still checks the current grant, session, store and claim. A qualified
closure, revocation, takeover, handoff or store change fences the affected
authority. Command replay keeps its existing receipt and token rotation rules.

For an agent's active top-level claim, `CLAIM_RECOVERY_REQUIRED` includes
`current_attempt_id`, `holder_is_caller: true`, `recovery_tool: "work_takeover"`,
and `source_recapture_tool: "work_source_capture"` for a source-backed retry.
The same currently authorized session and principal can send `work_takeover`
with the current ticket revision and a reason. The transaction ends the old
attempt and its children, and issues a new attempt and token for the current
binding. It keeps the scopes, review target and planned assignee. The ticket
moves into the caller’s Triage when the caller orchestrates one. An attempt
from a different store epoch requires the store recovery path.

A replacement with `pending_policy_revision` needs a fresh `work_checkpoint`
and `policy_acknowledge` on the new attempt. Gated commands return
`POLICY_ACK_REQUIRED` with `policy_revision`, `next_tool` and
`acknowledgment_tool`. For source evidence, run `work_source_capture` on the
replacement attempt before submission. Use the new capture ID and SHA-256.

`work_claim_recover` is a signed owner command for
`{project_id,task_id,attempt_id,expected_revision,expected_attempt_revision,original_command_id}`.
The retained successful claim receipt must name this ticket and attempt and
have proof from the same current owner device and generation. A successful
exchange rotates the token for the active attempt. The new token is returned
only in the immediate reply. To recover another lost reply, use a new
recovery command ID and the original claim command ID. `STALE_CLAIM` includes
the current attempt ID when available.

Signed owner `work_recover` takes the ticket and attempt IDs and their
current revisions, `action` and optional `observation_ref`. It returns the
exact qualified closure receipt when the host observation has released that
attempt. A qualified observation with unfinished source or child work reports
`NATIVE_CLOSURE_PENDING` and the recorded blocker.
`NATIVE_CLOSURE_UNPROVEN` reports `state: "unknown"` and the missing native
binding or process-and-registry closure capability. The trusted host
observation route owns the release transition.

Signed active-owner `policy_acknowledge` requires `task_id`, the ticket
`expected_revision`, `attempt_id`, `claim_token`,
`expected_attempt_revision`, `policy_revision` and `reason`. The matching
current implementation attempt needs a checkpoint under the pending policy.
A `task_id`, `attempt_id` or `claim_token` that does not match that attempt
returns `STALE_CLAIM`, including a ticket that the project does not hold.
Inactive owner acknowledgment continues to take the ticket revision and reason.
Signed `work_release` can return a proven retained owner review attempt to
the review queue using its current claim credential. Fresh review claims
require an independent eligible reviewer.

### Project and ticket projections and edits

Agents can change `brief` or `pinned_decisions` with `project_edit` or
`project_settings_save`. `project_edit` returns the committed project inline.
Agent `project_settings_save` accepts an operation for a context change. The edit
and notice job commit together, and delivery can start after success. The worker checks the agent's
current grant and examines up to 32 tickets per transaction, through the last
ticket present at the save. It sends one ordinary agent note per eligible
active ticket. For a pin-only change, the ticket's applicable decisions must
have changed. Notes and the page checkpoint commit together. A failed batch
rolls back and retries under the worker retry policy. A restart resumes from
the last committed checkpoint, and replaying the save returns its receipt.

The signed owner application save accepts `brief` and `pinned_decisions`
with the current project revision. A context-only save can omit `policy`.
An omitted context field keeps its saved value. An empty brief or pin array
clears that field. Send at most 25 pins with `body` and optional `id`, `title`,
`task_kinds`, and `tag_ids`. New pins receive server IDs. Existing IDs and
tag IDs must belong to the project. The save retains the previous context
and records the owner proof on the settings event. The server derives author
fields for changed pins and preserves attribution on unchanged pins. An
effective brief change sends an ordinary owner note to each active ticket.
A pin-only change sends a note when the active ticket's applicable decisions
change. The edits and notices commit together. The settings revision and
ETag advance with the change. Ticket directions and media approval use their
separately authorized commands.

`project_workspace_bind` requires the current `expected_revision` and an
owner signature, a canonical `root` descriptor and `machine_proof`. The root
descriptor carries an opaque UUID `root_ref`, decimal `device` and `inode`,
the canonical `root_fingerprint` and a display `label`. The fingerprint
is the canonical SHA-256 of `["checklist-cli-workspace-v1",root_ref,device,inode]`.
The proof binds the current enrollment and both live project grants to the
exact command and owner device. It includes `machine_id`,
`machine_generation`, `machine_grant_generation`, `expires_at` and
`signature`. The signature uses the enrolled machine P-256 key and the
`owner_workspace` envelope purpose. Its command and challenge IDs carry the
owner command UUID. The signed context binds the installation identity,
origin, current epoch, owner device and generation, machine grant generation,
root fingerprint and canonical command arguments before adding the proof.
Only the owner settings resource projects the current binding.

`attachment_reference_save` takes the exact ticket revision and current
workspace revision plus a machine-attested `file` with `local_ref`, `kind`,
`name`, `size` and `sha256`. Relink supplies both `attachment_id` and its
current `expected_revision`. When captured for a Human Request, the request
and form revisions and file question must match. A signed answer can select
that exact external reference using `files[].reference_refs` with attachment
ID, revision and SHA-256. Managed file answers use `object_refs`.

`source_execution_reveal` takes the current project binding and exact
`task_id`, `execution_id`, execution `expected_revision`,
`workspace_revision`, opaque `local_ref`, `sha256` and fresh
`machine_proof`. It returns the scoped local reference with the proof
deadline. Ordinary source execution reads carry the retained metadata.


`epic_delete` runs the [bounded deletion proof](schema.md#epic-deletion) and preserves
the source conflict codes. The route requires the current Epic revision.

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `epic_create` | `POST /v1/commands/epic_create` | Catalog, App |
| `epic_delete` | `POST /v1/commands/epic_delete` | Catalog |
| `epic_edit` | `POST /v1/commands/epic_edit` | Catalog, App |
| `epic_list` | `GET /v1/projects/{project_id}/epics`. Pass `epic_id` for one exact project-scoped Epic with full fields. An exact lookup returns the usual `groups` array without a cursor. Use at most one of `epic_id`, `key` and `cursor`. Owner catalog selectors `text`, `archived`, `include_archived=false` or `projection=summary` return compact rows with exact counts. Compact pages contain up to 50 rows and bound the key and name previews. | Catalog, App |
| `epic_save` | Docs alias. Route create to epic_create and update to epic_edit. |  |
| `group_membership` | `POST /v1/commands/group_membership` | Catalog, App |
| `policy_acknowledge` | `POST /v1/commands/policy_acknowledge` | Catalog, App |
| `policy_apply` | `POST /v1/commands/policy_apply`. Returns the committed project inline. | Catalog |
| `policy_get` | `GET /v1/projects/{project_id}/policy` or `GET /v1/queries/policy_get` | Catalog, App |
| `policy_preview` | POST /v1/commands/policy_preview. Read-only validation with an inline body. | Catalog |
| `policy_propose` | `POST /v1/commands/policy_propose`. Returns the stored proposal inline. | Catalog, App |
| `project_archive` | `POST /v1/commands/project_archive` | Catalog, App |
| `project_create` | `POST /v1/commands/project_create` | Catalog, App |
| `project_edit` | `POST /v1/commands/project_edit`. Returns the committed project inline, including on agent brief or pinned decision edits. | Catalog, App |
| `project_icon_clear` | `POST /v1/commands/project_icon_clear` | Catalog, App |
| `project_icon_import` | `POST /v1/commands/project_icon_import` | Catalog, App |
| Project icon lease | `GET /v1/projects/{project_id}/icon/lease` with `object_id`, `object_version` and `sha256` from the authorized catalog row. The owner or an agent with the project's current `project_list` authorization can lease the exact active icon. The no-store reply returns the project and object IDs, version, digest, size and short-lived transfer URL, expiry and headers. The transfer rechecks the grant and active icon. | Catalog, App |
| `project_list` | `GET /v1/projects` returns each authorized row's `grant_generation` and, for an available managed icon, `icon_asset.object_id`, `object_version`, `sha256` and `availability`. | Catalog, App |
| `project_resolve` | `GET /v1/queries/project_resolve[?project_id=&detail_level=scope\|full&filter=…]`. The caller's project resolution from its live binding and grants, with an optional explicit `project_id` (CL-637); no server path discovery. Defaults to `detail_level=scope` (binding-only, without duplicated candidates or project bodies); `detail_level=full` returns the selected project row (or compact candidates when unselected) with reusable sealed `context_versions`, and accepts `context_versions` (sent in `filter`) to omit unchanged blocks into `unchanged` (CL-719). | Catalog |
| `project_workspace_bind` | `POST /v1/commands/project_workspace_bind`. Signed bind or rebind to a canonical enrolled-machine root. | App |
| `project_settings_get` | `GET /v1/projects/{project_id}/settings`. Optional `revision` must equal the current `settings_revision`. Another revision returns HTTP 404 / `NOT_FOUND` with the current `settings_revision` in error details. The app's authorized owner projection includes the stored validated `archive_storage` policy or its default. Its ETag changes with the project and settings revisions. | Catalog, App |
| `project_settings_save` | `POST /v1/commands/project_settings_save` | Catalog, App. Signed owners can save project brief and pinned decisions against the current revision. |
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
| `task_bulk_edit` | `POST /v1/commands/task_bulk_edit`. The [bulk readiness change](../mcp-contract.md) accepts `to=ready` or `to=draft` and keeps each status. Large responses keep every applied row and revision. When snapshots exceed the transport budget, the journal keeps them for Undo. | Catalog, App |
| `task_bulk_undo` | `POST /v1/commands/task_bulk_undo` with the same bulk receipt projection. | Catalog, App |
| `task_complete` | `POST /v1/commands/task_complete` | Catalog, App |
| `task_context` | `GET /v1/projects/{project_id}/tickets/{task_id}/context`. The owner app uses `detail_level=full` for its `collections` page and may request an exact `inspection_manifest_id`. Authorized workers receive summary context or a `records` page with `detail_level=full` or `history_cursor`. The named GET `/v1/queries/task_context` takes `project_id` and `task_id`; `context_revision_id` selects a retained context snapshot in that project. A worker's `context_versions` object (sent in `filter`) omits project blocks whose versions are current ([project context versions](../mcp-contract.md#project-context-versions-cl-640)). | Catalog, App |
| `task_create` | `POST /v1/commands/task_create` | Catalog, App |
| `task_edit` | `POST /v1/commands/task_edit` | Catalog, App |
| `task_get` | `GET /v1/projects/{project_id}/tickets/{task_ref}` | Catalog, App |
| `task_handoff_prepare` | `POST /v1/commands/task_handoff_prepare`. Signed owner preparation for the current Codex fallback attempt. | App |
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

`triage_orchestrate` start, resume, takeover and checkpoint require an
eligible native enrolled session and current coordinator policy. The server
rechecks its exact principal, provider, installation, conversation and
project membership generation. A compatible verified same-conversation
reenrollment can resume under the current bindings. Takeover changes the
orchestrator while keeping ticket claims and membership. Signed owner finish
remains a separate permitted action. An atomic Done transition rechecks
every member's revision, completion and direction readiness before commit.

An owner can pass `detail_level=full` to either ticket context GET. The usual
ticket context fields are followed by `collections`, grouped by record family.
The page can contain attempts, checkpoints, manifests, review requests, verdicts
(`reviews`), findings, finding resolutions, source execution references, and
Human Request references with the exact latest saved response ID when one exists.
Read form details and responses through the existing scoped request resource.
Historical inspection exposes an exact retained original only when the immutable
attachment and object identity, version, byte count and digest are recorded and
still verified in the same project and ticket. A historical reference with
incomplete proof or unavailable bytes returns the recorded name, digest and
time with `availability: "not_retained"` and the label "file not retained".
Prior request forms and review comparisons expose up to 50 historical inputs
apart from current approval evidence. The original submitted `evidence`
keeps its stored contents. History can include sibling `inspection_targets`
when the complete projection fits. Use `detail_level=full` and
`inspection_manifest_id` on the same ticket context endpoint to page every
exact inspection target. This response carries `manifest_id`,
`inspection_targets`, `inspection_total`, `inspection_offset` and
`next_history_cursor`. Pass that cursor as `history_cursor` with the same
manifest. The 50-entry ordinal pages fence the manifest revision and digest
as well as the ticket, device and project grant. Verdict rows can include `evidence_refs` for
up to 20 available reports from the exact review attempt. Each link uses the recorded
object identity, its version, size and digest. Read those bytes through the existing
scoped `attachment_read` command. Claim credentials stay in the claim protocol.

The first page omits `history_cursor`. Later pages use `next_history_cursor` while
`has_more_records` is true. Pages walk records newest first, with records that have
no stored time (`created_at` null) last, and return up to 50 complete records
within the ordinary response budget. On the owner route a single record that
cannot fit returns `TICKET_CONTEXT_RECORD_TOO_LARGE`. Worker pages keep
a records budget separate from their bounded context and always return at least
one remaining record. The cursor expires after
24 hours and is bound to the ticket and record revisions, project, live grant generation,
owner device credential generation, authority epoch and store incarnation.
A changed binding or mismatched optional `expected_revision` returns
`CURSOR_RESET` if the owner still has project access. Revoked scope is refused
before the read. Worker and reviewer projections keep their existing scope and
response shape. Both GET pairs keep their existing client manifest entries.

`POST /v1/commands/review_prepare` accepts bearer-authenticated
`{project_id,task_id,review_request_id,target_manifest_id,gate,provider,expected_revision?}`.
The optional revision addresses the review request. The request must be queued
on the ticket's current immutable review target, and the provider must be
eligible under the project's effective reviewer policy. The response includes
the exact review context and contract hash with an instruction for a fresh
independent enrolled reviewer. The mode is `copy_instruction`.
`launch_available`, `session_connected` and `claim_acquired` are false.

### Media

| Swift method/tool | HTTP route or disposition | Source |
|---|---|---|
| `media_adopt_suggestion` | `POST /v1/commands/media_adopt_suggestion` | App |
| `media_approved_examples` | `GET /v1/queries/media_approved_examples` | App |
| `media_bulk_apply` | `POST /v1/commands/media_bulk_apply` | App |
| `media_bulk_get` | `GET /v1/queries/media_bulk_get` | App |
| `media_bulk_prepare` | `POST /v1/commands/media_bulk_prepare` | App |
| `media_bulk_selection` | `GET /v1/queries/media_bulk_selection`. Exact ordered bulk selection. | App |
| `media_context_approve` | `POST /v1/commands/media_context_approve` | App |
| `media_context_reconcile` | `POST /v1/commands/media_context_reconcile` | App |
| `media_decide` | `POST /v1/commands/media_decide` | App |
| `media_decision_list` | `GET /v1/queries/media_decision_list` | Catalog |
| `media_decision_withdraw` | `POST /v1/commands/media_decision_withdraw` | App |
| `media_example_read_lease` | `POST /v1/commands/media_example_read_lease`. Exact accepted winner original. | App |
| `media_example_read_release` | `POST /v1/commands/media_example_read_release`. Close the current owner device’s media reader hold. | App |
| `media_follow_up_record` | `POST /v1/commands/media_follow_up_record` | Catalog |
| `media_intake_capture` | `POST /v1/commands/media_intake_capture` | Catalog, App |
| `media_intake_confirm` | `POST /v1/commands/media_intake_confirm` | Catalog, App |
| `media_intake_get` | `GET /v1/queries/media_intake_get` | Catalog, App |
| `media_intake_preview` | `POST /v1/commands/media_intake_preview`. The verified broker resolves workspace paths to published media object IDs using the round's ticket scope. | Catalog, App |
| `media_intake_revise` | `POST /v1/commands/media_intake_revise` | Catalog, App |
| `media_item_counts` | `GET /v1/queries/media_item_counts` | App |
| `media_item_create` | `POST /v1/commands/media_item_create` | App |
| `media_item_get` | `GET /v1/queries/media_item_get` | App |
| `media_item_link_task` | `POST /v1/commands/media_item_link_task` | Catalog, App |
| `media_item_page` | `GET /v1/queries/media_item_page` | App |
| `media_item_update` | `POST /v1/commands/media_item_update` | App |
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
| `media_round_deletion_get` | `GET /v1/queries/media_round_deletion_get`. Observe active deletion or the latest stored scoped round receipt, including when the round is a tombstone. Completed reads page file outcomes with `limit` (default 50, maximum 200) and `cursor`, and report `has_more`. When it is true, `next_cursor` identifies the next page. | Catalog, App |
| `media_round_finish` | `POST /v1/commands/media_round_finish` | Catalog, App |
| `media_round_get` | `GET /v1/queries/media_round_get` | Catalog |
| `media_round_header` | `GET /v1/queries/media_round_header`. The open round header includes unfiltered `closure_readiness` counts and up to 20 exact blocker references from the verified published manifest. | App |
| `media_round_link_task` | `POST /v1/commands/media_round_link_task` | Catalog, App |
| `media_round_list` | `GET /v1/queries/media_round_list` | Catalog |
| `media_round_page` | `GET /v1/queries/media_round_page` | App |
| `media_round_publish` | `POST /v1/commands/media_round_publish`. Workers supply explicit `items`. The App may also supply a caller-bound `selection` from the native publication preview. | Catalog, App |
| `media_round_send_result` | `POST /v1/commands/media_round_send_result` | App |
| `media_round_successor` | `POST /v1/commands/media_round_successor` | Catalog, App |
| `media_suggest` | `POST /v1/commands/media_suggest` | Catalog |
| `media_suggestion_dismiss` | `POST /v1/commands/media_suggestion_dismiss` | App |
| `media_type_adopt` | `POST /v1/commands/media_type_adopt` | Catalog, App |
| `media_type_adopt_starter` | `POST /v1/commands/media_type_adopt_starter`. A signed owner can adopt a built-in starter using the live project revision or the current owner `media_navigation` ETag. The server supplies its definition and records the owner proof. | Catalog, App |
| `media_type_create` | `POST /v1/commands/media_type_create` | Catalog, App |
| `media_type_get` | `GET /v1/queries/media_type_get` | Catalog, App |
| `media_type_list` | `GET /v1/queries/media_type_list` | Catalog |
| `media_type_restore` | `POST /v1/commands/media_type_restore` | Catalog |
| `media_type_retire` | `POST /v1/commands/media_type_retire` | Catalog, App |
| `media_type_revise` | `POST /v1/commands/media_type_revise` | Catalog, App |

Publication preview and selection cursors carry the first page's ready-set
basis and bind the current round revision and context. A mixed Draft lists
both ready and unready rows in item ID order. Each row includes
`publication_ready`. Intermediate pages return `selection: null`. The last
page returns `next_cursor: null` and a `selection` with `item_count`, `digest`
and the opaque `window`. The count and digest cover only the ready rows across
all pages, in item ID order. The digest binds each ready item's ID and revision,
Draft target ID and prospective review basis. The last page carries a selection
even when the ready count is zero. Publishing requires at least one ready item.
Publication recomputes readiness under the write fence.

Selected-file intake checks the exact object bytes. PNG validation checks chunk framing and CRCs and decodes a bounded pixel stream. Color profiles and text stay in the managed original. Self-contained MP4 and
QuickTime inputs require local, supported AVC or HEVC video and optional AAC
audio. Each track needs local sample descriptions and a nonempty sample table
whose chunks lie within media data. Malformed recognized video or PCM WAV
inputs and invalid UTF-8 return an `invalid` row with a format-specific code.
An unsupported movie codec reports `MEDIA_UNSUPPORTED_CODEC`.

The private recovery worker completes both restore commands on their original leased operations.
It authenticates and decrypts the managed backup and verifies its restored PostgreSQL catalog and
managed objects. Preview returns a bounded summary. Create returns an isolated copy ID and a fresh
fenced incarnation with dispatch quarantined. Both commands preserve the running store and keep
private paths out of the receipt. Staged uploads and unsupported recovery locators return
`RESTORE_SOURCE_UNSUPPORTED` before queueing. A Finder import requires an
owner-authorized, purpose-limited staged source, an exact manifest and
member proof, and verification in an isolated restore target. The result
of that verified import must be a server backup ID. The current worker
accepts IDs from the managed backup catalog. A Swift backup folder carries
a database digest and a managed-member inventory. Its logical store ID
and captured SQLite incarnation need to be checked against the signed
source selection. The offline move converter takes a separate source
fence and sealed move bundle. This path does not accept a Finder folder
on behalf of the restore command.
A missing target configuration returns
`RESTORE_TARGET_UNAVAILABLE`. Failed verification returns `RESTORE_VERIFICATION_FAILED`.
WAL-checkpoint (`wal_lsn`) generations authenticate and verify their manifest, `checklist-wal-checkpoint/1`
descriptor and sealed managed objects, then return `WAL_CHECKPOINT_HOST_RESTORE_REQUIRED` with the
verified PITR coordinates (`base_backup`, `end_lsn`, `restore_point`, `timeline`, `event_head`,
`ledger_sha256`, `wal_segment`, managed counts) because physical base+WAL recovery runs on the host.
Failure to retire temporary staging returns `RESTORE_CLEANUP_FAILED`.
Production promotion follows the explicit procedure in [migration](migration.md).
Historical assistant artifacts, storage families,
host exchange frames and status payload fields in the old MCP documentation are data,
not additional public tools.

## Top-level schema rules in the published catalog

Claude Code skips every MCP tool whose `inputSchema` has `oneOf`, `anyOf`, `allOf`,
`not`, `if`, `then` or `else` at its top level. Codex shows these tools.
The server publishes one catalog that both hosts can use.
`Tool::definition` removes each top-level combinator from the published `inputSchema`.
It keeps `type`, `properties`, `required`, `additionalProperties` and nested combinators.
It appends one rule sentence to the tool's description from a fixed table:

| Tool | Rule sentence |
| --- | --- |
| `epic_list` | Give at most one of epic_id, key or cursor. |
| `media_follow_up_record` | Give exactly one of task_id or reason. |
| `media_intake_preview` | Give exactly one of sources, text or tsv. |
| `triage_transition` | Give exactly one of triage_id or group_id, and exactly one of action or target_status_id. |

The handlers still refuse every excluded combination with `INVALID_INPUT`.
A registry test fails on a published top-level combinator, on a lifted tool with no
sentence and on a sentence for a tool with no top-level combinator.
The catalog difftest accepts the removed combinator for these tools only. Since CL-638
every published description starts with the tool's set label (`Work: `, `Coordination: `,
`Review: ` or `Admin: `) before this sentence, and the difftest accepts a changed
description only when it starts with that label
([tool sets](../mcp-contract.md#tool-sets-and-descriptions-cl-638)).

## MCP write outcomes and error recovery (CL-636)

Every Rust MCP tool reply (`POST /mcp` and Rust broker channels) preserves existing `error.code`, `error.details`, `command_id`, and `command_outcome` fields while adding structured `write_outcome` and `recovery` metadata to `structuredContent` (and keeping `content[0].text` in sync on server-emitted replies). Pure read-only successes — including `attachment_read` with the default `representation: "metadata"`, which executes without command admission — omit `write_outcome` and `recovery`. Tool errors from reads and writes always include both.

### `write_outcome` values

- `rejected_before_execution`: validation, scope, authorization, busy/transient pre-execution refusal, or recoverable queued `OPERATION_INTERRUPTED`; no semantic write occurred.
- `accepted`: durable long-command operation accepted and in flight (`command_outcome: "accepted"`).
- `unknown`: outcome could not be confirmed (`COMMAND_OUTCOME_UNKNOWN`, `OBJECT_TRANSFER_IN_FLIGHT`, `COMMAND_RESULT_EXPIRED`, `EFFECT_REQUIRES_RECONCILIATION`, running `OPERATION_INTERRUPTED`, `COMMAND_ADMISSION_REQUIRED` with `command_outcome: "unknown"`, or transient/non-applied `RECEIPT_UNAVAILABLE`).
- `stale_inputs`: supplied revision, claim, cursor, evidence, policy, membership, bulk row, or prerequisite precondition is stale; nothing applied.
- `terminal_failure`: terminal domain or idempotency rejection (`IDEMPOTENCY_CONFLICT`, `REVIEW_INDEPENDENCE`, `POLICY_DENIED`, non-recoverable `OPERATION_INTERRUPTED`, `OPERATION_RESTORED`, or other terminal refusal); nothing applied.
- `applied`: mutation committed and applied, including ordinary succeeded writes, raw succeeded replies (`message_send`, `task_bulk_edit`, `task_bulk_undo`, raw receipt reads), and permanent `413 PAYLOAD_TOO_LARGE` (`result_too_large`) projection refusals on committed writes.

### `recovery` shape, `intent_policy`, and safe `next_action`

`recovery` is emitted on errors, `accepted` operations, and `unknown` outcomes with fields:

- `code`: stable error code (or `OPERATION_ACCEPTED` / `COMMAND_OUTCOME_UNKNOWN` on accepted/unknown non-error receipts).
- `write_outcome`: matches top-level `write_outcome`.
- `affected`: `{field?, resource}`.
- `current_revision` (optional): non-negative integer when authorized and applicable; omitted on auth denials and `NOT_FOUND`.
- `retry`: `{retryable, intent_policy, advice}` where `intent_policy` is one of `do_not_retry`, `reuse_original_intent`, `reconcile_original_intent`, `new_intent_after_change`, or `wait_for_operation`.
- `next_action` (optional): `{tool, kind: "read" | "command", arguments, description}`.

`next_action.arguments` is built strictly from allowlisted, validated selectors:

- Secrets (`claim_token`, bearer tokens, command admission proofs, opaque cursors), malformed inputs, and foreign or missing identifiers are never echoed.
- Authorization denials omit foreign IDs and direct callers to `project_list` or `service_info`; `NOT_FOUND` omits the missing ID and directs callers to the matching scoped list read.
- `review_context` is emitted only when all five required fields (`project_id`, `review_request_id`, `task_id`, `target_manifest_id`, `gate`) are safely present; otherwise recovery falls back to `task_context` (with a valid task selector) or `task_list`.
- `group_membership` with `kind: "epic"` routes to `epic_list` (with `epic_id` when valid) rather than `triage_list`.
- `CURSOR_RESET` on reads strips the stale cursor and keeps safe filters; on writes (`direction_cursor`) it points to `task_context` (or `batch_get`/`task_list`).
- `CLAIM_RECOVERY_REQUIRED` and self-held `CLAIM_CONFLICT` suggest `work_takeover` (`kind: "command"`) without echoing `claim_token`; peer-held `CLAIM_CONFLICT` points to read-only `task_context`.
- `TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED` (the orchestrator's own session after a re-enrollment, on `group_membership` or `task_create` with `triage_id`) suggests `triage_orchestrate` (`kind: "command"`) with `project_id`, `triage_id`, `expected_revision`, `action:"resume"` and a fixed reason. `task_bulk_edit` Triage rows report the same code per row: each refused row in a preview's `rows` and in `BULK_CONFLICT` `details.rows` keeps `triage_id`, `orchestrator_session_id`, `expected_revision` and `resume_command`, and a `BULK_CONFLICT` with such a row suggests the same resume, built from the first such row. `TRIAGE_ORCHESTRATED` from a `triage_orchestrate` resume by a different session suggests `action:"takeover"` with `project_id`, `triage_id` and the caller's validated `expected_revision`, without a reason (CL-779).

### Client/broker decoration and safe replay

All broker-handled error paths in `checklist-client-transport` and `checklist-client` (`work_source_capture`, `local_asset`, `source_operation`, workspace setup, attachment refusals, file-scope refusals, refresh failures, and `COMMAND_OUTCOME_UNKNOWN` / `COMMAND_ADMISSION_REQUIRED`) pass through idempotent client recovery decoration without modifying already-decorated server replies.

For safe replay: omit `command_id` on every fresh write so the broker obtains a server-issued admission (`COMMAND_ADMISSION_REQUIRED` rejected before execution advises omitting client `command_id`); reconcile `unknown` outcomes with `command_status` before retrying; reuse an original `command_id` only with identical tool and arguments; and start any changed write as a new intent (omit `command_id`). Retries never duplicate committed writes or broaden authority. `checklist-client-transport` retries a request itself at most once, after a connect, request or body transport error (such as a dropped idle connection) but never after a timeout, and only for GET, HEAD, read-only MCP calls (CL-672) and the POSTs that only mint a value: `/v1/command-admissions`, `/v1/auth/token/challenge` and `/v1/auth/agents/challenge` (CL-708). A write that fails in transport returns a network error without a transport retry; the broker replays an admitted MCP write once with the same command ID and admission, so the server applies it at most once. The token refresh and agent enrollment finishes are never replayed: they always open a new connection. The client reuses a pooled connection only within 1.5 s of its last response, because the server closes an idle keep-alive connection after 3 s (CL-708). See the full [MCP error recovery contract](../mcp-contract.md#error-recovery-and-write-outcomes-cl-636).

## External issue integrations (`CL-751`, `CL-754`, `CL-755`)

The [integration routes](../external-integrations.md#72-http-routes) support account setup, project links, check runs and external items. **Setup authority** means the owner, a designated Checklist orchestrator or an agent with an eligible project write grant. The [authorization rules](auth.md#external-integration-principals-and-credentials-cl-751-cl-754) also restrict which accounts that agent may manage.

GitHub and Sentry device authorization uses the owner-signed credential staging route. The Mac sends `method_kind: "oauth_start"` with `secret_payload: "start"` (and optional `connection_id` when reconnecting an existing account), then `oauth_poll` with the opaque poll handle as the secret payload. On `oauth_start("start")`, `checklist-server` and `checklist-integration-edge` resolve the public OAuth client ID in priority order: (1) operator-pinned edge env var (`CHECKLIST_GITHUB_OAUTH_CLIENT_ID` / `CHECKLIST_SENTRY_OAUTH_CLIENT_ID`), (2) the provider's saved public client ID in `checklist.integration_oauth_clients`, or (3) `OAuthTokenBundle.client_id` decrypted in memory by `checklist-integration-edge` from the target or latest non-revoked `oauth_token` connection ciphertext. If none is available, the edge replies with `unavailable`, and the owner can start a grant with `start:<public-client-id>` (8–64 ASCII letters, digits, hyphens or dots). When an env var is configured, `start:<public-client-id>` is refused; when only a saved DB/ciphertext client ID is present, `start:<public-client-id>` may replace it (and registration failure replies include `editable_client_id: true` so the Mac offers replacement). Verified public client IDs are persisted to `checklist.integration_oauth_clients` atomically when `integration_connect` or `integration_connection_edit` commits (never on rejected/uncommitted staging attempts) and lazily backfilled via `ON CONFLICT DO NOTHING` on background OAuth refresh rotations. No redirect URL, client secret or organization is accepted. Each call requires fresh owner proof. An agent, machine or web browser cannot start or poll a grant.

While pending, `oauth` contains `status: "pending"`, `poll_handle`, `user_code` and the current minimum `interval` in seconds. Other statuses include `unavailable`, `device_flow_disabled`, `invalid_client`, `registration_rejected`, `denied`, `expired`. The edge maps provider errors to these fixed statuses and discards provider descriptions and links. A rejected registration never starts a grant. All these replies have an empty `credential_handle`. Only the trusted Mac displays the user code. The approval site is fixed by provider. The edge alone receives the provider device code, access token and refresh token. After approval, the standard five-minute credential handle replaces the progress reply and seals the encrypted OAuth token bundle (`access_token`, optional `refresh_token`, public `client_id`, `access_expires_at`, optional `refresh_expires_at`). Use `setup_method: "token"` for connect. The stored kind is `oauth_token`; when a refresh token is stored, `expires_at` reflects long-term refresh authorization expiry (or `null` if omitted by the provider) and the server serializes single-flight access-token rotation per `connection_id` via `POST /internal/integration-edge/refresh-oauth` with atomic compare-and-swap ciphertext persistence before use. An edit replaces the kind, expiry and credential together. Reauthorize only if a refresh token is revoked, rejected or lapses (`needs_attention` with `credential_expired` or `credential_rejected`), or for legacy non-refreshable tokens. Neither staging nor connection selects a project source.

Browser clients can read integration status and source information on authorized tickets. Browser tokens receive `403 FORBIDDEN` on integration setup, staging, app registration, client queries and commands, checks, resume and webhook routes. The `integration` event family signals changes. Ticket `View` and `task_list` accept `source_provider` and `external_state` filters when `sources` is present. Both `work_submit` and `task_complete` accept an optional `external_note` (1–4,000 UTF-8 bytes).

| Method / surface | HTTP route | Class & access |
|---|---|---|
| Credential staging | `POST /v1/integrations/credentials/stage` | Client, owner-signed or trusted broker. Device authorization requires the owner. Responses use `no-store` and stay outside the command journal. |
| App flow start | `POST /v1/integrations/app-flow/start` | Client; owner-only (`HUMAN_CHANNEL_REQUIRED` for non-owners). |
| Browser status view | `GET /v1/integrations` | Browser (`projects_read`, `limit,cursor`, `schema_version: 1`, `no-store`, scoped strong ETag). |
| Gitea webhook nudge | `POST /v1/integrations/webhooks/gitea/{link_id}` | Client (HMAC nudge); constant-time `X-Gitea-Signature` HMAC-SHA256 over raw body, discards payload and starts/joins a project check run. |
| `integration_providers` | `GET /v1/queries/integration_providers` | Client; Catalog, App. |
| `integration_list` | `GET /v1/queries/integration_list` | Client; Catalog, App (project-scoped; zero secrets). |
| `integration_status` | `GET /v1/queries/integration_status` | Client; Catalog, App. |
| `integration_scopes_list` | `GET /v1/queries/integration_scopes_list` | Client; Catalog, App (edge scopes + workspace git-remote/Sentry suggestions). |
| `integration_link_preview` | `GET /v1/queries/integration_link_preview` | Client; Catalog, App (dry-run count). |
| `external_item_get` | `GET /v1/queries/external_item_get` | Client; Catalog, App (stored snapshot or `refresh=true`). |
| `integration_connect` | `POST /v1/commands/integration_connect` | Client. Setup authority required. |
| `integration_connection_edit` | `POST /v1/commands/integration_connection_edit` | Client. Setup authority and current revision required. |
| `integration_disconnect` | `POST /v1/commands/integration_disconnect` | Client. Setup authority and current revision required. |
| `integration_settings_save` | `POST /v1/commands/integration_settings_save` | Client. Setup authority and current revision required. Set the interval to 0.1–720 hours or `null` to turn off automatic checks. |
| `integration_link_create` | `POST /v1/commands/integration_link_create` | Client; Catalog, App (owner-signed or project agent with `agent_rule_changes=allowed`). |
| `integration_link_edit` | `POST /v1/commands/integration_link_edit` | Client; Catalog, App (owner-signed or project agent with `agent_rule_changes=allowed`, revision-checked). |
| `integration_link_remove` | `POST /v1/commands/integration_link_remove` | Client; Catalog, App (owner-signed or project agent with `agent_rule_changes=allowed`, revision-checked; preserves tickets & `external_items` tombstones). |
| `integration_links_resume` | `POST /v1/commands/integration_links_resume` | Client; App **owner-only** (not in agent MCP catalog; resumes `paused_restore` links). |
| `integration_check_start` | `POST /v1/commands/integration_check_start` | Client. Project checks require owner authority or a project write grant. Global checks require setup authority. |
| `external_item_link` | `POST /v1/commands/external_item_link` | Client; Catalog, App (owner or project worker). |
| `external_item_unlink` | `POST /v1/commands/external_item_unlink` | Client; Catalog, App (owner or project worker). |
