# SQLite data mapping

The inventory below was measured 1 December 2026 on the sole backup allowed by the brief.
Python SQLite used `mode=ro&immutable=1`, `query_only` and a registered
`checklist_storage_v2` string comparison. The database file was **3,461,836,800 bytes**.
No field values other than record type labels were needed. Sizes are decimal bytes.

## SQLite tables

Text sizes sum `length(CAST(column AS BLOB))` over text columns, with null contributing
zero. They exclude SQLite page, index, numeric and integer row overhead. Record-type
sizes below count only `data`, so their sum is lower than the table's measured total.

| Source table | Rows | Text bytes | Max text bytes per row | Target and disposition |
|---|---:|---:|---:|---|
| metadata | 36,677 | 37,440,833 | 61,846 | Classify every row by source key contract. Preserve canonical state/receipts via the mapping below, recreate ephemeral state. |
| commands | 87,239 | 1,093,689,045 | 2,659,897 | `commands(principal,command_id,legacy_digest,result,payload_id,state,replay_until)`. Decode known envelopes with the durable allowlist. Reserve each original accepted UUID and retain its source principal and digest. Use verified legacy bindings on replay. Strip live handles and retired contents. Preserve scoped digest tombstones and eligible status-only receipts. |
| events | 545,522 | 150,250,214 | 30,477 | `event_ids(id,seq,occurred_at)`, `events` with same seq/ID, project/entity, actor/kind and UTC time. A known event with an exact project ID and no entity ID has project visibility. Apply original scrub/redaction and recursively strip live capabilities before retaining event bodies. |
| cursors | 0 | 0 | 0 | No target. All old cursors bind the old incarnation; return `CURSOR_RESET`. |
| records | 126,816 | 1,779,284,846 | 4,992,101 | Convert by type below. Preserve `id,project_id,revision` as shared columns or exact historical metadata. |
| sqlite_sequence | 1 | 6 | 6 | Read the allocated event high-water separately. Set the head to the greater of this value and the greatest retained sequence. Reserve original event IDs; preserve gaps and deleted tails. The schema allocator stays internal. |

Largest examined record identifier width was 79 bytes. Largest examined event actor and
command principal width was 146 bytes. Rebuild storage indexes from the imported rows
and issue new cursors under destination authority. The destination's Agents cursor
revision frontier starts at zero. Clear `agents_scope_revision` after the import
triggers build the indexes, leaving no scope revision rows ([index finalization](../../server/crates/checklist-store-records/src/importer/project/indexes.sql#L5-L7)).
For each project, status, tag, group, task,
message, request, delivery and media-round deletion receipt, copy SQLite
`records.rowid` from the fenced snapshot to the target's private `storage_order`.
Both group kinds use the same source order. Command row IDs belong to the separate
SQLite command table and do not advance the record order or target allocator.
Keep cross-project order where the projection uses it and keep the original order
within each project for inbox delivery. Begin shared live allocation above the
greatest imported ordinal. Publish neither source row IDs nor target ordinals.
Known events on a scoped project, ticket, Epic or Triage keep project history
visibility. Conversation events retain the participant boundary. The exporter's
unknown event variant and events without a proved visible scope stay owner-only.

## Value comparison

The verifier compares typed canonical values. Object key order follows UTF-16
code units, and array order and duplicate elements are significant. JSON numbers
compare as exact decimal values, including values outside the IEEE 754 safe
integer range. Equivalent decimal spellings represent the same JSON number.
A number, numeric string, boolean, byte string, null and absent member have
distinct representations. Offset-bearing strings embedded in JSON keep their
original text.

The following conversions occur at named storage boundaries.

| Rule | Accepted representation | Refused near match |
| --- | --- | --- |
| Typed SQLite envelope integer | The exporter writes wide SQLite integers used as envelope fields, such as event sequences and record revisions, as canonical decimal strings. Numbers inside stored JSON retain their type and exact source token. | A PostgreSQL JSON number cannot match a retained source JSON string. |
| Typed integer or byte count | The source reader decodes integer fields and canonical base-ten strings for their declared numeric SQL columns, ordinals, sizes and counters. | Reject booleans, fractional numbers, signs on positive strings, leading zeroes and surrounding whitespace. PostgreSQL numeric columns must return JSON integers. |
| Typed flags | The projected default is false for absent or null optional flags. Compact inventory executable flags use integer 0 or 1 and are decoded before comparison. | Reject storage flags supplied as strings or numbers and compact flags supplied as booleans. |
| Typed timestamp | A timestamp with `Z` or a numeric offset and up to six fractional digits maps to its UTC instant. The separately declared replay sentinel remains `infinity`. | Reject missing offsets, excess precision and changes to any JSON text timestamp. |
| PostgreSQL digest column | The PostgreSQL accessor decodes the `\x` prefix and exactly 64 lowercase hexadecimal digits. Source digest text stays exact. | Reject non-hex, wrong lengths, uppercase and unprefixed target values. |
| UUID column | A dashed UUID can be encoded in either hex case. Its typed destination form is lowercase and dashed. | Reject braces, undashed values and non-UUID text. Legacy identifiers that use text columns keep their exact bytes. |
| Unordered inventories | Compare row membership and multiplicity independently of retrieval order. Order files and entries by their defined keys before hashing. | Reject a missing, changed or repeated occurrence. Keep the order of JSON arrays, payload parts and source ordinals. |

Swift retention marks and numeric storage-hold and recipient-target expiries
use their original binary64 seconds and microsecond rounding to derive typed
timestamps. The historical detail still holds the exact source JSON number.

### Sealed row stream names

A version 1 manifest binds each exact `(table, label)` pair to its row file
under `records/`. The filename is `TABLE--LABEL.ndjson`. In the filename only,
lowercase ASCII letters, digits, hyphens and underscores stay literal. Every
other UTF-8 byte is written as `~hh` with two lowercase hexadecimal digits.
For example, `command-operation-purge-epoch:` ends in `~3a` and the singleton
`command-operation-purge-epoch` has no suffix. Case-only and Unicode spelling
differences have different names even on a case-insensitive filesystem.
The manifest keeps the original label, and each staged row part uses the sealed
path. Readers also accept historical version 1 paths with trailing colons
omitted, provided each file belongs to exactly one family. A family without a
stream has a null path. Managed payloads keep their content-addressed
`managed/SHA256` locators.

### PostgreSQL text and JSON input

The move screens the retained source before a destination is created. U+0000 in
text or decoded JSON, an unpaired surrogate in a value or member name, invalid
UTF-8, malformed JSON, out-of-range numbers and values outside destination
limits refuse the move. Valid surrogate pairs and literal escape spellings
remain intact. PostgreSQL 19 `numeric` supports 131,072 integral digits and
16,383 fractional digits. PostgreSQL `jsonb` can change number formatting.
The verifier compares exact decimal values in the stored graph and exact framed
bytes in staging. [PostgreSQL numeric types](https://www.postgresql.org/docs/19/datatype-numeric.html) · [PostgreSQL JSON types](https://www.postgresql.org/docs/19/datatype-json.html)

After export, the importer runs its own row conversions and SQL argument
encoders in memory before any destination exists. The same text check covers
every field bound through `pg_text`, including the session provider. The
independent verifier also compares its SQLite-derived projection with the
sealed export before provisioning.

The [move limit table](../../server/crates/checklist-move-json/src/limits.txt)
supplies the importer and verifier. Sizes below are inclusive.

| Value | Limit and source refusal |
| --- | --- |
| Sealed row | 16,777,216 UTF-8 bytes, counting the compact envelope, key, escapes, original number tokens and LF. The reader accepts values at depths 0–127, including the sealed body wrapper. Preflight screens source rows and measures actual sealed streams before provisioning. |
| PostgreSQL evidence row | 33,562,624 UTF-8 bytes, counting LF and PostgreSQL's fixed-point numbers, JSON separators and escapes. Preflight checks full reviews and budgets the other projected rows, typed copies and joined documents. Those estimates reserve up to 8,192 bytes for fixed SQL fields and proof framing. Staged and payload hex charge two bytes per source byte. Replay and graph hashes return fixed-size rows. |
| Indexed identity | Every mapped entity_id column, including sessions.id, accepts 1–512 UTF-8 bytes. The staged unique key accepts at most 2,688 bytes of canonical JSON for the table and key tuple. An escape can expand the tuple even if each ID fits its typed column. |
| Logical payload | Canonical payloads, including reconstructed receipt and backup payloads, accept up to 16,777,216 bytes. Payloads above 122,880 bytes are stored in ordered parts of up to 262,144 bytes. Preflight checks the assembled payload size. |
| Manifests and managed objects | The sealed move manifest accepts 134,217,728 bytes and the capture manifest accepts 536,870,912 bytes. A managed object key accepts 1–1,024 UTF-8 bytes. A captured object accepts at most 10,000 parts of 8,388,608 bytes. Check generated keys, manifest sizes and captured object sizes before provisioning. |

Capability redaction follows the source JSON type at each recursion level.
String rules and the command array rules apply to strings and arrays
respectively. Retained review checks and command replays preserve decimal
numbers and wide integers, including numeric bytes fields. The exporter and
verifier use the same [locator and character table](../../server/crates/checklist-cli-move/src/move_tool/export/redaction.json).

| Boundary | Numeric representation |
| --- | --- |
| SQLite records, event bodies, command results and JSON metadata | Read the SQLite TEXT bytes, then decode each JSON number from its original token. Retained fields keep the token through export projection and JSONL serialization. |
| Stage admission and reopening | Read the sealed stream as bounded bytes, validate its JSON and number range, and write the original frame to bytea. Projection reads those same bytes. |
| Inline and directly projected PostgreSQL values | Decode into a distinct number value that retains its exact source token. The same SQL JSON encoder binds receipt, record, event, cleanup-head and storage-history fields. PostgreSQL interprets the token as numeric. |
| Split receipts, archive records, and assembled replay payloads | Encode compact parts from exact decimal values. A read of jsonb or parts for assembly uses text and parses it again without binary64. Part bytes stay sealed by their stored digest. |
| Source export and projected graph verification | Decode source and PostgreSQL numeric values in Python using integers or Decimal. The wire validator checks compact JSON while preserving number tokens. Graph comparison normalizes equivalent decimal spellings. |
| Typed expiry and command-retention timestamps | Round the legacy Swift seconds to UTC microseconds for the typed timestamp only. |

Use the [destination and field inventory](../../server/crates/checklist-difftest/fixtures/7Ac/text-input-inventory.md)
for byte, character and source-specific limits. `small_json` uses the PostgreSQL
native jsonb limit for storage, including `reviews.details`. The old 262,144-byte
rendered cap was lower than valid Swift review and note sizes. Swift bounds the
number of review checks to 100 and the number of additional requirements to 100.
It has no aggregate byte limit on a review and no byte cap on a free-form check
item. REST and MCP admit up to 1,048,576 bytes per new review record, review draft
or batch review request within the existing frame envelope. This covers the
protected backup's oversized review. The SQLite ceiling, server input frame,
move frame, native jsonb and indexed identity ceilings apply independently.

The source scan checks grammar and scalar input limits. The final typed
projection supplies the single PostgreSQL frame admission check before
provisioning. Native JSONB uses PostgreSQL numeric display scale, and a copy
stored as SQL text adds the outer string's escaping. Split payload evidence
uses the part and proof hex lengths. The complete frame includes UTF-8,
separators and the terminating LF.

The private refusal lists up to 1,000 affected fields and the total. Each entry
gives the record kind, original stable ID, field path, reason and measured size.
The rehearsal from the newest protected backup makes this check available
before cutover.

The destination's typed-record triggers index retained strings and object keys up
to 512 UTF-8 bytes. Preserved source payloads contribute matches to existing Epic
IDs under their source identities. The verifier compares all resulting edges,
including reference tokens used by Epic deletion, attachment retention, object
cleanup by ID or key, and media deletion. Unprovable payloads keep their separate
typed proof records.

## Record types

The max and total columns are UTF-8 JSON data bytes. Read and validate typed fields. Put
only declared residual fields in the target's family-specific `details`. Capture every
transform, strip and retirement reason in the import manifest's counts. Preserve optional
field absence and historical type variants where they are observable. Free text, author
snapshots and historic details remain private and scoped. A purged or already-redacted
payload stays redacted.

Projection v9 applies defaults to absent Swift fields in typed destination columns.
The retained JSON body keeps each field's original presence. An absent project
policy, taxonomy, settings or context revision starts at 1. The ticket counter
also starts at 1. Absent Epic and Triage counters start above the greatest
valid positive number already used by that group type, or at 1 in an empty
group. The project key prefix defaults to `TASK` and the absent rule-change mode
defaults to `allowed`. An absent cleanup settings object enables both cleanup
switches with the legacy 15-day period. A present cleanup settings object must
supply its switches and period.

Taxonomy sort order defaults to 0, live ticket readiness to `draft` and relation
state to `active`. Purged ticket tombstones keep their absent readiness. Message
kind defaults to `note` and request state defaults to `pending`. Request
and response form revisions and the response row revision default to 1. Archive,
Trash, purge, retirement, action, pickup, original retention, unlink, owner
participation, blocking and snooze flags default to false. An explicit null
in a required value or a non-positive revision or counter is refused.

Swift creates a work submission's initial review requests without a creation
timestamp. The importer uses the creation time of that request's exact
same-project, same-ticket manifest. An explicit request timestamp takes precedence.
The original body keeps the omission. An explicit null or a missing matching
manifest fails projection.

Reader holds expire when imported. If their attachment no longer exists in
the same project, clear the typed attachment link and keep the original
attachment ID in the hold's historical JSON. Durable holds still require
their scoped target when they name an attachment.

| Source type | Count | Data bytes | Max bytes | Target | Transform and retention |
|---|---:|---:|---:|---|---|
| `attachment` | 23,473 | 25,713,790 | 1,720 | attachments and object_references | Type name, mode, availability, digest, size, artifact/ticket/review targets and hold flag. Resolve path/preview_path to exact original/preview versions; keep loss, immutable target, author and capture history. External links produce no object. |
| `attempt` | 3,608 | 26,047,084 | 119,935 | attempts, historical_file_scopes, reservations | Copy task/session/principal, phase/state, parent, review request, gate and policy revision. Retain file scope ordinal, canonical/declared paths and access in historical_file_scopes, even for an unavailable original root. History supplies no physical identity. Only fresh verified binding and live authority checks can create active file reservations. Preserve weighted lane units and the exact capacity parent, immutable draft/report/snapshot, progress, return Triage and takeover lineage. Drop token_hash and fence former live state during promotion. |
| `batch` | 720 | 1,773,313 | 20,583 | batches and batch_members | Type phase, Triage/policy revisions and digest. Expand members in recorded order with task/revision and stable snapshot. Keep checks, policy and preparation identity. |
| `batch_claim` | 694 | 346,245 | 864 | workflow_records | family=batch_claim; parent_id=batch_id, actor=principal. Keep batch digest and exact attempt ID set. |
| `batch_disposition` | 2 | 1,449 | 832 | workflow_records | family=batch_disposition; parent_id=batch_id, actor and disposition→state. Keep Triage, session and reason. |
| `checkpoint` | 1,041 | 889,416 | 3,361 | workflow_records | family=checkpoint; parent_id=attempt_id; task, time and principal. Keep progress text, session and direction IDs. |
| `delegation` | 25 | 29,664 | 4,932 | workflow_records | family=delegation; parent_id=attempt_id, task and state. Keep target session/domain/generation, reserved scopes and accepted child attempt. |
| `delivery` | 41,993 | 36,928,973 | 1,088 | deliveries | Type message, recipient and attempt IDs, mapped generation, role, timestamps and queue/push/hook states. Keep transport/reaction/resumption lineage and distinguish never dispatched, refused, delivered, acknowledged and unknown. Retain proved provider effect and dedup IDs. Quarantine live dispatch; a missing response stays unknown. |
| `finding` | 1,026 | 1,520,809 | 4,203 | findings | Type ticket, gate/severity/state, first review and latest resolution. Keep cause links, exact evidence refs, snapshots and actor attribution. |
| `finding_resolution` | 850 | 872,387 | 1,910 | workflow_records | family=finding_resolution; parent_id=finding_id, task, actor and disposition→state. Keep manifest, review, waiver kind, evidence and immutable reason. |
| `group` | 253 | 565,428 | 56,014 | epics or triages; triage_orchestrations | Split by exact kind. Copy stable key/title/revision/archive. Preserve purpose, brief and historical snapshots. Derive current membership from canonical intervals; compare old members/task_ids. Unpack current and historical orchestration references, retain actor and fence current authority. |
| `manifest` | 1,405 | 90,282,294 | 590,991 | manifests, manifest_contributors, payloads and object_references | Type ticket, attempt, policy/acceptance revisions, digest and time. Unnest contributors in order; preserve actor/domain, gate and policy snapshots. Put immutable evidence document in bounded payload parts with referenced object versions. |
| `media_review_context` | 1 | 1,488 | 1,488 | media_records | Type family, author time and origin; preserve approval context, signature, project revision and exact record references. Historical proof stays historical. |
| `media_review_type` | 1 | 1,486 | 1,486 | media_records | Type family and state; retain title, starter, draft/adopted version refs, enabled flag and adoption history. |
| `media_review_type_revision` | 2 | 3,528 | 1,823 | media_records | Type family and type_id; retain closed schema, rubric, signature and authored references. |
| `message` | 12,553 | 17,250,161 | 39,018 | messages | Type subject and conversation, author, kind, origin, body, reply, requires_action and pickup_pending. Classify human/system sentinels with typed attribution and no real session FK. Preserve source labels and optional audience presence, with separate effective routing. Preserve exact human response, mention policy, correction, omission and routing lineage. Never synthesize a recipient. |
| `native_closure` | 505 | 388,535 | 1,362 | workflow_records | family=native_closure; parent_id=session_id, state, observed_at→created_at. Keep both evidence bases, provider/domain lineage and fenced/released attempt IDs. |
| `ordinary_mention_plan` | 2 | 3,084 | 1,655 | workflow_records | family=ordinary_mention_plan; task, actor, time and used state. Keep exact bindings, selections and digests. Outstanding plans expire on new incarnation. |
| `policy_proposal` | 2 | 104,198 | 52,205 | workflow_records | family=policy_proposal; actor and state, retain mode, digest, proposal/project versions, prospective effects and policy. Stale previews require fresh validation. |
| `policy_revision` | 14 | 8,512 | 903 | project_revisions | family=policy_revision; policy_revision→version. Preserve closed policy body and definition history; disable retired assistant routing. |
| `profile` | 2 | 509 | 296 | internal_receipts | family=legacy_profile, immutable historical display metadata. Never a credential, routing target or restored named integration. |
| `project` | 5 | 41,316 | 13,453 | projects, project_revisions and object_references | Type name/key, counters, revision heads, archived, agent_rule_changes and cleanup switches. Keep current brief/pins/settings/provenance and work-health configuration. Migrate active icon by digest. Current local root/grants become re-pair prompts, not authority. |
| `project_context_revision` | 21 | 114,941 | 11,294 | project_revisions | family=project_context_revision; project_revision→version. Keep brief/decision revisions, previous context and approved origin. |
| `relation` | 823 | 296,707 | 724 | relations | Type source and raw target IDs, kind, required and state. Preserve removed/unresolved rows and source/target legacy refs/actors. Known foreign and cycles fail validation. |
| `request` | 43 | 118,368 | 5,112 | human_requests, request_responses and object_references | Type task, blocking/state, owner snooze, form revision and target IDs/hash. Map an absent legacy state to the empty value used by the Overview predicate. Map requester kind and original label separately from nullable verified session/generation. Owner and system sentinels grant no session. Preserve questions, file requests, previous forms and continuation snapshots; expand responses by stable response ID with legacy owner origin preserved and no new signature. |
| `review` | 1,392 | 24,442,974 | 291,325 | reviews | Type exact request, task, manifest, gate, actor, verdict and supersession. Preserve assessment/checks, findings/resolutions, inspections, blocked-on role, return lineage and immutable requirement snapshot in native jsonb. |
| `review_request` | 1,405 | 542,046 | 1,997 | review_requests | Type task, manifest, gate/state, prior request and time. Preserve latest verdict, supplemental evidence, not_run checks and current return lineage. |
| `session` | 2,741 | 2,114,061 | 2,296 | sessions and session_projects | Type provider, native identity where attested, state/time and map opaque authorization generation. Expand project associations in the verified source enrollment order into `inbox_ordinal`; preserve history and label provenance. Drop live pairing and assistant grants. Verified re-enrollment restores eligible authority at the new generation. Scope comes from current authority; the ordinal supplies order only. |
| `source_capture` | 519 | 70,733,168 | 225,564 | workflow_records, payloads and object_references | family=source_capture; task, parent_id=attempt_id, captured_at→created_at. Keep repo/base/Git/index/relevance digests, ordered files, link text and checksums; resolve snapshot_path to managed entries. |
| `source_execution` | 8 | 408,417 | 66,051 | workflow_records and object_references | family=source_execution; task, parent_id=attempt_id, actor, state/time. Keep stdout digest/metadata, captured inputs and stop proof. Map managed output; PID and working-directory values are historical observations only. |
| `status` | 37 | 7,247 | 239 | statuses | Copy typed name, category, display, sort_order, retirement and revision. Do not infer category from name. |
| `storage_hold` | 1,935 | 904,903 | 474 | storage_holds | Type holder reference, kind/state/expiry/attachment. Resolve object where available. Preserve durable Keep/media/ref holds; expire read leases from the previous incarnation. |
| `storage_job` | 26,254 | 1,460,584,541 | 4,992,018 | storage_jobs, storage_job_items and worker_jobs | Type kind, cause, state, parent command, counts, byte summary and error/time. For `cause=media_round_delete` on a deletion receipt, verify legacy `task_id` equals `round_id` where both exist. Map it to the same-project `media_round_id`, leaving the ticket FK null. Resolve a deleted round to its scoped tombstone. Keep the original receipt ID, first-reply state, and ordered descriptor pages/items including initial files and page-generation identity. Pre-CL-450 audits can omit `kept_attachments`. A matching inline first reply can omit it or carry an empty array, the default added by later legacy readers. Both source values are retained as stored, with zero kept items and an empty list on the current deletion read. An explicit audit array must match the reply array in order. Ticket cleanups use the ticket FK. Preserve intent, author, conditions, policy and settled outcomes; rebuild only supported current jobs from exact ownership. |
| `tag` | 16 | 2,825 | 200 | tags | Copy typed name/color/retirement/order/revision. Ticket tag_ids become scoped join rows. |
| `task` | 1,543 | 3,488,370 | 18,085 | tickets and ticket_tags | Type key, Epic/status/attempt/manifest, title, priority/order, readiness, archive/trash/purge, and valid close timestamps. Convert planned assignment union to typed owner/session plus original provenance. Keep acceptance and work-health fields; keep exact minimal purged tombstone. |
| `task_alias` | 90 | 54,956 | 619 | workflow_records | family=task_alias, task, actor and state. Keep original alias bytes/namespace, import origin and retirement. No alias becomes mutation authority. |
| `task_session` | 19 | 8,450 | 445 | workflow_records | family=task_session, task, parent_id=session_id and state. Keep purpose, original generation/domain and exact timestamp; fence live authority. |
| `taxonomy_revision` | 20 | 45,710 | 3,462 | project_revisions | family=taxonomy_revision; taxonomy_revision→version. Keep exact status/tag snapshots and protected graph. |
| `triage_membership_exit` | 707 | 674,860 | 1,048 | triage_memberships | Join existing interval by membership ID, materialize exit ID/time/reason and retain old actor, status, manifest, Triage/key/title/revision and move target. No new live membership. |
| `triage_membership_interval` | 1,066 | 750,009 | 778 | triage_memberships | Type Triage/ticket IDs and join time, keep attributed historical snapshots; set exit fields only from matched exit. Compare one open interval against current Triage projection. |

Map legacy generation strings by a deterministic per-session mapping of distinct opaque
values to positive integers, retaining legacy display references. Use the same map for
session, attempts, recipient, orchestration and delegation snapshots. Check canonical
old-current equality before mapping. Mint a strictly newer generation on re-enrollment.
Unknown generations stay historical/fenced; do not represent them as an active binding.

### Conversation proof at cutover

The legacy store has no native conversation proof state. Preserve the fenced
session history above and apply [the destination migration](../../server/crates/checklist-store-core/migrations/070201_conversation_proof.sql).

| Destination object | Move disposition |
|---|---|
| `sessions.reported_conversation_uuid`, `sessions.conversation_proof_location`, `sessions.reported_uuid_collision` | Require SQL NULL on every imported session. Legacy conversation identifiers remain historical. Fresh destination activity can record proof, reports and collision flags after cutover. |
| `sessions_live_reported_claude_uuid` | Install and audit the partial unique index. Its imported UUID claim set is empty. |
| `agents_conversation_proof_location()` and the `agents_roster_sessions.agents_conversation_proof_location` trigger | Install and audit both definitions and pin the routine ACL. With the imported proof fields unset, roster items retain their independent historical projection without proof, report or collision fields. |
| `sessions.agents_conversation_proof_changed` trigger | Install and audit it. Subsequent proof field updates invoke the existing roster refresh. |
| `auth_challenges` and `identity_challenge_bindings` | The existing destination challenge tables start empty. UUID claims and collision flags use the session fields above. |

The expected target graph includes the session fields, empty challenge relations,
derived roster rows, schema definitions and deployment ACLs.

### Destination workspace and roster records

The Swift source has no typed rows for these PostgreSQL families. Verify that
each table is empty before cutover. Preserve legacy attachments and fenced work
history through their existing mappings.

| Destination tables | Source of new rows after cutover |
| --- | --- |
| `owner_workspaces`, `owner_file_references` | Fresh owner approvals bound to the destination workspace and installation. |
| `roster_session_roles`, `roster_attempt_roles`, `roster_orchestration_roles` | Role statements from enrolled workers on the destination. |
| `roster_physical_hosts`, `roster_host_history`, `roster_machine_host_history` | Destination machine reports and owner host updates. |
| `machine_capability_history` | Owner-approved capability changes on the destination. |

Verify that `roster_machine_host_history_id_seq` is at its initial value of 1
with `is_called=false`. Its definition and ownership are part of the schema audit.

### Registered families absent from the measured snapshot

These rows complete the 64-family Swift registry. Preserve original IDs, project
scope, revisions and typed lineage. Column names below describe targets. Decode
family-specific residual fields with the source registry and the durable allowlist.
A missing historical edge stays explicitly unresolved. A required live edge must
validate before promotion.

| Source type | Target | Transform and retention |
|---|---|---|
| `cleanup_job` | storage_jobs, storage_job_items | Copy job ID, task, preview ID and its plan digest, task/settings revisions, enqueued time, grace/deadline, attempts and settlement. Expand selected originals with exact digest, attachment revision, size, outcome and reason. Preserve completed and canceled histories; revalidate pending effects. |
| `cleanup_preview` | cleanup_previews | Copy record ID and cleanup_preview_id separately, task/settings revisions, plan fingerprint and digest, ordered attachments, holds, counts and archive settings. Bind prior apply history by exact same-project ticket/preview/digest in the corresponding job. Keep applied history and current unexpired descriptors. Import keeps an unapplied preview current for no more than one day after issue and requires the destination's fresh preview/authorization for application. Native live previews keep Swift's revision/settings/digest check. |
| `conversation` | conversations, conversation_participants | Copy owner_participant and created time. Expand exact participant IDs and original generation map; link messages by conversation ID and preserve reply allowances and consumed state. Owner access follows the trusted channel. Worker history and replies require the exact current generation; historical participants stay fenced. |
| `direction_disposition` | direction_dispositions | Map message_id as direction_id, ticket and optional current attempt ID. Keep actor/session label, delivery, typed response_ref, addressed or waived state and timestamps. Retain waiver kind, reason and origin; scope linked evidence. Keep for completion and history proof. |
| `handoff` | handoffs | Copy from attempt_id, target_session_id, target_generation and target_domain, state and summary. Preserve accepted attempt_id, attributed history, timestamps and prior/from lineage. Do not re-enable offered authority. |
| `import_receipt` | workflow_records and payloads | family=import_receipt, exact receipt/scope ID, lifecycle state, origin and source namespace/digest, plan and project/ticket mappings. Retain rollback guards, receipts and expected re-export history as inert data. |
| `import_record` | import_records, payloads | Copy import_receipt_id, source_namespace, source_family, source_id, original row identity and full reviewed inert payload (including source envelope). Reject or document removed capability fields. Keep archival history for import_receipt_get, re-export and guarded rollback. |
| `media_bulk_chunk` | media_records and payloads | Bind bulk operation, action order/ordinal and exact row targets plus per-row results. Retain finished or partial lineage; reconcile pending work before any authority. |
| `media_bulk_operation` | media_records and payloads | Bind project/action, digest, approved ordered selection and resulting chunks/receipts. Keep immutable plan and terminal outcomes. |
| `media_candidate` | media_records and object_references | Bind item/target/revision, attachment versions, author and candidate evidence. Keep immutable target/hash before approval. |
| `media_context_attention` | media_records | Bind type/round/context and current evidence revisions, attention state and reason. Retain history and verify derived current status. |
| `media_context_reconciliation` | media_records | Bind exact prior/current context and review/round refs, recorded decision/origin and rationale. Keep immutable resolution. |
| `media_intake` | media_records and object_references | Bind type/round, order, author and mode, frozen plan, state, receipts and exact verified captured byte versions. Fence stale staging/source capabilities. |
| `media_intake_chunk` | media_records and payloads | Bind plan/intake, ordinal and ordered exact row membership; retain digest and immutable results. |
| `media_intake_plan` | media_records and payloads | Bind intake and destination revisions, included/skipped inputs, order and plan digest. Retain immutable approved scope and state; require fresh authority for application. |
| `media_intake_row` | media_records and object_references | Bind intake/plan source row and stable order, action/state, receipt, resulting item/take and exact bytes. Keep missing/excluded outcomes. |
| `media_item` | media_records | Bind type/round, version heads and item state plus target/candidate/decision/rework relations. Retain deleted tombstones instead of restoring deleted graph. |
| `media_item_target` | media_records and object_references | Bind exact item, revision and rendition/attachment digests, author/time and original target shape. Keep immutable evidence. |
| `media_owner_decision` | media_records and object_references | Bind exact target/candidate and inspected versions, closed decision, origin and authored context. Preserve legacy owner provenance without new proof. |
| `media_rework_link` | media_records | Bind originating item/target/decision to exact rework ticket and resulting candidate; keep state, reason and repair/release history. |
| `media_round` | media_records | Bind type revision and current manifest/context, state, publication and deletion receipts. Derive a minimal scoped tombstone from the settled receipt and committed lineage when the round row is absent. Reserve the ID without live fields. See [move staging](migration.md#stage-and-verify). Retain independent references. |
| `media_round_manifest` | media_records, payloads and object_references | Bind exact round version, ordered item/target identities, digests and published refs. Keep immutable proof subject to original deletion rules. |
| `media_suggestion` | media_records | Bind item, candidate/target and original source, revision, suggestion and immutable authorship. Never imply an owner decision. |
| `recipient_target` | recipient_targets | Copy stable ID, scoped profile/session and session revision, task scope, principal, sender authorization scope and original incarnation/300 s expiry. Preserve attributable routing history and linked replies. Quarantine every imported target, including unexpired bindings. |

Set `object_references.linked_at` to the sealed capture time for every imported
object edge, including primary, live and historical references. Primary edges
use the bundle's `captured_at` directly. Derived edges inherit that time from
the imported object's `created_at`
([primary edges](../../server/crates/checklist-store-records/src/importer/project/records/storage/references.rs#L114-L125),
[media edges](../../server/crates/checklist-store-records/src/importer/project/records/storage/media_links.rs#L247-L256),
[historical artifact edges](../../server/crates/checklist-store-records/src/importer/project/records/storage/artifact_links.sql#L40-L45)).

Set active media terminal membership (`media_terminal_links` with a null
`unlinked_at`) to PostgreSQL's `-infinity` for `linked_at`. This is the baseline
for captured membership without native link history ([index finalization](../../server/crates/checklist-store-records/src/importer/project/indexes.sql#L1-L3)).

The verifier enumerates file authorities from the captured SQLite rows. It binds
originals, previews, icons, execution output, source captures, deletion and import
dispositions, and historical catalogs to their exact source records and locators.
Verify relative locators or resolve absolute locators only against the preserved
source root and recorded relocation bindings. A rehearsal uses the original
root recorded in its protected backup when a copied store retains absolute
locators. Check any allowed file omission
against the stored loss or cleanup proof. An older snapshot without a managed
loss protocol may use an `already_missing` descriptor only if the cleanup
receipt lacks an absence protocol and the descriptor does not mark absence
without unlink. A capture-side inventory entry cannot
supply its own owner, path or reason for absence. A matching import job can
prove retained preview bytes. Its last-known digest and size do not change the
Swift preview descriptor used to identify a loss or cleanup proof. Uncommitted import bytes,
pending deletion bytes and retained unavailable originals stay in the verified
private import namespace. They confer no active application reference. A
receipt-less finalized import requires exactly one original descriptor. It
keeps either the separately verified scoped object or its exact recorded loss.

The signed target graph includes the verified schema definitions and pinned
deployment ACLs for the schema, relations, columns, routines and domains. The
audit pins the event parent's table defaults and checks each monthly partition
against them. Garage must list exactly the journaled object keys and namespace
token with no unfinished uploads.
Cutover compares a fresh SQL graph digest before promotion under the same lock
and reads the pre-promotion replay rows in that SQL snapshot.

## Metadata dispatch

Classify exact keys and recognized namespaces from the supported Swift schema version.
The import must fail closed on an unknown family/key until it has reviewed rules.
Never round-trip all source metadata into a live untyped map.

The move preserves Swift's backup retention settings and restore receipt as typed
historical workflow records. Those records do not supply destination consent or
change its count-only backup policy. The orchestrator head keeps the grant ID,
revision and both event frontiers. A historical registration has no current grant.
Triage history uses the latest retained revision of each orchestration ID from the
group row or its scoped events. Finished, resumed and taken-over rows keep the
original end time and predecessor. A source-active row is fenced at capture.

| Swift metadata family | Target and transform |
|---|---|
| `checklist-orchestrator-designation` | Map exact revision and grantID to orchestrator_head, retaining confirmationSequence and lastRevocationSequence even when registration is null. Copy home project/session/generation and separate answer project, request/response, text and time as legacy history. Resolve the answer from its exact persisted pair and corroborating event; ambiguous authority stays fenced. |
| `ticket-cleanup-first:<project>` | Copy first settled receipt ID to project_cleanup_heads after scoped receipt validation. A historically absent/retired dependency is recorded as such. |
| `ticket-cleanup-planning:<project>` | Copy user-visible plan counters, fingerprint, phase and receipt reference to project_cleanup_heads.planning. Preserve recorded observations. |
| `ticket-cleanup-pass-results:<project>` | Copy ordered recent chunk results and exact receipt IDs, fingerprints and retirement marks to project_cleanup_heads.pass_results. Compare them with the retained storage jobs. |
| `ticket-cleanup-backup-seen:<receipt-or-page>` | Copy the parsed source metadata row-order watermark to `legacy_backup_seen_rowid` on the exact storage job or descriptor page. It addresses the source backup-generation row space only. Initialize `last_backup_proof_order` to null and wait for newly verified target backup proof. |
| `ticket-cleanup-copy-retry-seen:<receipt-or-page>` | Set `legacy_copy_retry_consumed` on the exact storage job or descriptor page from key presence, including retained canceled and completed receipts. Never reset a consumed retry. Preserve an unconsumed allowance under the original predicates and current proof checks. |
| `ticket-cleanup-{cursor,next,sweep-next}:<project>` | Recompute scheduler state from current store/clock and policy. These cursors and scan times carry no authority. |
| `command-operation-purge-epoch`, `command-operation-purge-epoch:<project>` | Initialize fresh monotone store/project fences while retaining recognized historical lineage. An imported pre-cutover epoch can never authorize a changed result publication. |
| `command-operation:<operation-id>` | Map original UUID, method, scope, digest, state/uncertainty, canonical result, immutable historical error-slot link and original removal scope, and parent authority. Map safe inline interruptions to the current typed code and independent deadline, including when no private slot exists. Keep any superseded private slot and retirement. Reconcile failed backup metadata only when both rows match the verified enclosing source incarnation and exact semantic receipt. Preserve result, expiry and ID with no redispatch. Keep a terminal backup error unchanged without proof. Incarnation change fences readmission. Keep result and error tombstones, including [attachment read tombstones](#historical-attachment-read-status). |
| `restore_receipt` | Preserve exact restore generation, captured source boundary and verified fence as historical recovery evidence. It does not renew an owner answer or grant. |
| `backup-retention-settings` | Preserve the rule, confirmation history and ordered pin manifest SHA-256 values in `legacy_backup_retention`. A settings pin can exist without a pinned generation row. |
| `preupgrade_snapshot`, `backup-protected-history` | Preserve current and earlier upgrade protection receipts in `legacy_backup_retention` with their source operation, manifest and migration evidence. Omit source filesystem paths. |
| Store identity, incarnation, schema/backup upgrade ledgers | Record the source ID, incarnation fingerprint and supported schema as historical migration receipt. Start a fresh server ID/incarnation, migration ledger and verifier keys. No raw secret. |
| Command operations, accepted backup writes, attachment/source intent journals | Reconcile against consistent captured state and original command ID/digest. Populate operations and canonical result references. Convert unmatched or legitimately uncertain records to fenced terminal observations. Re-admit a pending file intent only after current object/revision/authority proof. |
| Routine command result marks, purge/deletion barriers and projected results | Use existing retirement and completed marks, then recompute replay deadlines. When original time cannot be established from trusted marks/associated receipts, keep a safe result for 30 days from cutover unless already explicitly retired. Preserve content-free deletion guards. Never turn retired results into a new operation. |
| Backup generations and historical backup catalog | Keep typed generation/receipt counts, protection, digest and verified manifests. An imported generation has no target `cleanup_proof_order`. Publish newly verified independent proof as described in [objects](objects.md). |
| Backup retention, automatic triggers, active holds and owner notice receipts | Preserve rule settings and history. Inherited confirmations, jobs, paths and credentials stay inactive. Only fresh current-incarnation consent can enter `backup_retention_confirmations`. Rebinding the destination does not establish rule consent. |
| Native enrollment, sessions, scoped grants, relay/hook observations and close/restart receipts | Preserve attributable public history and lineage. Fence tokens and old native capabilities. Qualified owner/agent authority must be established by the new identities. Preserve pending human response evidence. |
| Project root bindings, workspace keys, files/bookmarks and role bindings | Preserve only project relationships and redacted historical references. Regrant on enrolled machines. Strip old credentials, local file capabilities and any executable form. |
| Managed missing settlements, policy/retention receipts, deletions and byte progress | Preserve exact references, author, state and descriptor digests. Mark unfinished deletion as requiring new proof. Preserve protected terminal outcomes and backup attention. |
| Cursor seals, read leases, health/retention scan cursors, ephemeral staging, cached summaries, retry counters and UI-only preferences | Recreate from live configuration/DB or keep local to the original app. Keep canonical due work, semantic attempt history and effective policy. Ephemeral values supply no proof after cutover. |

### Historical operation errors

The legacy operation failure writer uses a private command key derived from
the principal and `error:<operation-id>`. It stores a digest of
`operation-error:<original-intent-digest>`. The result reports the original
client command ID, while the operation metadata names the private key. The
importer and independent verifier require the same principal, the derived
operation and error keys, the matching intent digest, and the original
reported ID for a retained error. The exporter seals a pruned receipt as
a content-free tombstone without a reported ID. Its linked slot stays expired.

The target keeps one private `operation_error` receipt under the derived key
with `semantic_committed = false`. The original command retains its canonical
receipt or its proved operation anchor. When replay supplies a verified legacy
principal binding and the exact original intent digest, admission resolves the
original operation and reads its private receipt for a terminal failure. A
later successful retry keeps its own outcome and the old error remains private
history. The projection binds the canonical and private identities separately,
including the error's body digest or expiry. Both importer and verifier use
projection version 8.

### Historical attachment read status

An imported `attachment_read` in the verified source incarnation keeps its
recorded `succeeded` state when its exact parent command carries the legacy
`attachment_read_expired` tombstone. Keep the terminal time and any stored
result expiry. The expired command retains `semantic_committed = false` and
has no result or payload reference. The operation adds no semantic commit and
cannot readmit or redispatch. Canonical result lookup treats the reply as
expired, as Swift did. For other success records the exact commit check still
applies.
Missing or incompatible parent evidence and foreign incarnations cannot
establish this historical status exception.

Use [migration](migration.md) for counts, per-family hashes, object inventory and promotion
verification. [Storage baseline](../database-storage.md) and
[routine retention](../routine-record-retention.md) define the original dispositions.
