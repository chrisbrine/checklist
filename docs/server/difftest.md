# Differential tests

Run a selected script through the current reachable Swift MCP shim (baseline), the Rust
stdio shim and the new server's Streamable HTTP MCP endpoint. Use the signed Swift GUI baseline and the signed Rust owner route for trusted actions.
Use the HTTP/app transport for scoped projections and SSE. A deliberately distinct change
in the plan gets an explicit comparator entry and its own target assertion. Do not
silence changed domain behavior with a general exclusion.

## Fixture and runner

A script contains a version, roles, fixture identities, ordered operations and optional
barriers. Each step has an ID, caller, method, parameters, output-reference bindings and
assertions. Supported callers are owner, worker, independent reviewer, orchestrator,
verified child, revoked/foreign worker and machine fixture. The checked-in fixture uses
synthetic names, notes, files, timestamps and project data. Use real native evidence in
later provider-specific qualification. The Rust runner uses normal owner admission and key-bound pairing with an isolated,
explicitly configured fixture signing key. Its trust root and observation hooks are
absent in production and inaccessible to worker fixtures.

Use an owned, empty baseline [disposable slot](../test-instances.md). From a fixed existing
test-signed stage use `script/test_instances.py create --slot N --stage <stage> --ticket
<tracking-key> --session-id <owning-native-session>` (default empty seed), then
`script/test_instances.py start --slot N --headless`. Verify the slot marker, distinct
origin/storage/build identity and authorized workspace before invoking the slot's shim.
Create fixture projects through the slot-specific CLI with `project_create` from the
authorized workspace. Never fall back to installed/live Checklist. Use real distinct
enrolled worker and independent reviewer sessions when their domain authority is
part of the case. Use headless Swift for worker-only traces. An owner step requires
the paired path below. Rust fixtures use
an isolated PostgreSQL schema or database and S3 prefixes/bucket on a disposable stack.
Use equivalent verified bindings and scoped grants. No tests change these outside the
fixture. Record preexisting processes and paths. After capture, use
`script/test_instances.py destroy --slot N` and stop owned Rust fixture processes.
Keep redacted evidence outside the slot. Report incomplete cleanup.

Store scripts under `server/crates/checklist-difftest/fixtures/<package>/`, with one
fixture per named case. From `server/`, the runner interface is `cargo run --locked -p checklist-difftest
-- compare --suite <package> --swift-slot N --rust-url <fixture-origin> --evidence
<owned-output>`. The runner accepts `--case` for a named affected case and refuses a
missing baseline, live origin or mismatched target. Cap individual calls and bound
startup/poll operations. The runner records both build fingerprints, protocol versions,
fixture digest, capabilities, stderr status and failure seed. Record first differing
step plus its safe field paths. Agents in the recorded fixture remain distinct identities.

### Trusted Swift GUI baseline

2D establishes this path on a synthetic test-signed stage. Verify slot number,
stage fingerprint, test workspace marker, expected synthetic DB root and bundle
signature. Start the owned slot with `script/test_instances.py start --slot N --gui`.
Require the `Checklist Test N` bundle/window and synthetic data strip. Use the native
Swift trusted owner channel through the test app's real UI. For example set **Agents may change this project's rules and settings** in the synthetic project's Settings and save. Later cases answer
real forms, approve exact evidence and exercise media/restore UI on the disposable
slot with approved synthetic inputs. Headless shim/IPC supplies no owner authority.

Use UI automation only to exercise the real controls. The optional stage-only
observation hook is read-only. It can report sanitized method, fixture step, command
UUID, exact target revisions, result/error and resulting event ID at the GUI transport
boundary. Compile it only into the synthetic test stage, bound it to the verified
slot and require the runner's owned evidence channel. It may not submit, modify or
sign a command. Correlate the exact before/after scoped read, UI action, reply and
canonical event/response IDs. Compare role and origin, command outcome and result
against the paired Rust run. Never record signatures, capability values, private
paths or raw provider material. Fail the case if attribution or either required
baseline route is unavailable. After evidence capture close the slot app, destroy
the owned slot and restore the user's Checklist window if it was present.

The 2D harness gate runs one actual worker project settings read and one actual
owner-only settings save/reload through that GUI. It verifies the exact command
and observation receipt, a worker denial for the same mutation, and a paired
Rust signed result from 3A0. Do not defer this proof to the suites that require it.

## Normalization and comparisons

- Bind generated IDs at first definition to a typed symbolic name. Assert uniqueness
  and consistent use in later replies, receipts and event refs. Map subject IDs,
  session IDs, generation identities, link and operation IDs across runs. Never
  normalize caller-provided keys, gate names, reasons, policy outcomes, ordinals or
  revisions. Never rewrite arbitrary strings that happen to look like IDs.
- Use a controlled wall clock on Rust and supplied event timestamps where accepted.
  Map server-generated times to logical step roles. Verify ordering, monotonicity,
  causality and TTL with tolerances in the Swift slot; use a bounded test clock in
  Rust for exact deadlines. Keep declared durations and known fixture times. Hash
  fixture content, file bytes and manifest data under each backend's canonical form.
  A match in timestamp display style cannot substitute for correct age.
- Normalize dynamic signatures, tokens, ETags, URL/query encodings and cursors only
  at declared paths. Assert they are bound and transition/expire correctly. Never
  store plaintext tokens or signed URLs in trace artifacts. Require correct scope and
  integrity on tamper/wrong-principal tests.
- Preserve list order where specified. Sort unordered sets by their stable symbolic
  key. Match status/revision, domain error code/details, event kind/subject/provenance,
  accepted operation phases, policy fence, owner origin, delivery state and follow-up
  state. Include absence versus null, unknown versus false and metadata versus bytes.
  After each mutating phase compare independent bounded resource/history reads.
- Compare complete tool catalogs for supported roles/setup and verify actual registered
  handlers, with permitted drops/promotion of HTTP-only admin actions in a small
  declared list. Assert absence of both private Codex hook methods on every
  model-visible catalog, while checking their authorized private shim routes. Compare input fields, requiredness, conditionals, enum domains and
  output shape. Preserve user-visible directions where the source contract fixes them.
- Declared transport differences are Unix-socket local path versus HTTPS URL handle,
  signed owner proof versus trusted channel, old setup generation versus new enrollment
  proof, legacy long poll versus SSE, and explicit S3 Trash retention. Normalize files
  to exact representation, bytes/size/digest, availability and hold outcome, including
  stdio's converted legacy file result. Separately assert URL validation and canonical
  scoped cursor/etag rules. Existing local native relay may be disabled in fixtures.
  Test recorded route truth and pending pickup; no fake push success.
- Concurrent requests use a runner barrier and symbolic winner. Allow either actual
  winner, then verify a single authority and matching losing code/side effects. Inject
  disconnect immediately before and after commit, repeat the same command, revoke
  while leased, restart during backup/cleanup, and read both stable terminal receipts.
  Unknown before honest reconciliation is an outcome, never renamed as success.

## Merge and promotion gates

The [package table](work-breakdown.md) names the pre-merge component commands.
The integrated `3A`–`3H` suites run in 3I after all actual domain, owner, 4A/4B
storage and 5B transport dependencies merge. The 2D synthetic baseline gate is
runnable earlier through 3A0. For each suite use the fixture command above.
Selected component parity may run earlier when its real dependencies are present.
Do not require a 3B merge to wait for 3C/3D claims or a 3G merge to wait for 4A
bytes. Real provider suites run in their 6A–6E packages. 6A and 6D both require
3I before their native gates run. 6A uses the actual assembled enroll/claim/submit
path, including the 3D provider. 6D uses the assembled submit/review path for the
verified capture target. Component fixtures can run sooner. 9A and 9B qualify the same
immutable candidate with the applicable integrated and installed gates.

| Suite | Required differential proofs |
|---|---|
| 2D | Worker read and signed owner save/read/denial with exact command/result/event correlation. |
| 3A projects/tickets | Scope, policy, Ready/queue, taxonomy remap, bulk undo and Active facets. Compare real Mac global Overview and project projections, internal substring and locale matches, eligible/inaccessible note text, Triage-purpose/header-only hits, distinct counts, Previous and relevant/foreign edit resets. Use four eligible Overview requests whose insertion order differs from timestamp and ID. Compare the first three and full count, each allowed search field, all excluded states, and source-ordered status/tag/Epic/Triage facets across projects. Include never-used Epic success, previously used, unexplained revision, unsupported own event kind, foreign/projectless reference and concurrent incoming reference. A long unrelated note below the payload bound cannot block proof. An oversized logical payload does block proof. |
| 3B Triages | Helper/plan versus orchestrator claim, actual review return, one Triage across verified host rebind, start/finish/takeover, archive and atomic transition. Barrier at optimistic discovery, then move a member with the same eligible caller before transition. Reconcile the membership set; no partial effects. |
| 3C claims | Reopen or status remap racing claim/complete, canonical alias and cross-project shared ancestor, >512-byte canonical path, weighted siblings at capacity, required vs ordering-only, owner assignment, accepted child/parent, recovery and closure evidence. Load an ended attempt with an unavailable historical root and verify exact history with no live conflict. Refuse recovery of the ended attempt and of a fenced unfinished attempt lacking fresh verified physical binding. Compare same-ticket and wrong review targets. |
| 3D review and batches | Exact target and contributor independence, later gates, paused stale review, every verdict, failed-only recheck, atomic publication and sibling outcomes. Force bounded `BATCH_REVIEW_RETRY`, retry identical intent and keep the original operation. |
| 3E communication and requests | Exact recipient/participant generation, stale omission, pickup/queued/refused/unknown/delivered/ack distinctions, duplicate suppress, exact and consumed replies, superseded/partial owner answer, designation home versus answer scope and revoke versus an older answer. Compare explicit project and all-project inbox order across multiple internal pages. Use an enrollment order different from project ID order and delivery ordinals different from tied/backdated timestamps. Preserve malformed count and recovery fields. Disabled assistant contact stays unavailable. |
| 3F health/history/streams | Event ordering, rollover at UTC month boundary, backdated insert and non-prefix hole, withheld prefix, designation change between catch-up pages, stale authorization/ETag, skipped NOTIFY with same primary and old tag on a new incarnation at equal revision. Lose a command response after commit, publish its cursor to another client, then offer a primary missing the receipt and ID reservation. Refuse same-incarnation continuity. After explicit recovery and re-enrollment require cursor reset. Refuse the original ID with its old proof, without proof and with a new proof for a different ID. Check zero writes and dispatches for the lost ID. Check terminal replay with a retained receipt and execute a genuinely new intent once, including on retry. Keep the deployment fenced if the old issuer cannot be fenced or any execution route lacks the current-proof check. Compare health with known wait, pending ask and accepted child. |
| 3Ga–c media | Authoring and immutable target, selected-file preview, intake/publish with exact bytes, owner and worker channel, decisions/rework, independently held take, exact deletion and redacted result. Prepare → purge → publish for same-project, store-wide selected-owner files and a foreign-project control. Include round deletion without a same-ID ticket and preserve descriptor pages, original reply and scoped `media_round_deletion_get`. |
| 3Ha–c operations/retention | Check first restart before any private slot, queued/rejected and running/unknown outcomes, original-ID replay and second restart with older private error. Test the typed projection's expiry independently of the superseded slot and refuse readmission after current expiry. Compare lost commit and definite refusal. Inject late advisory failure after committed backup and stale failed metadata. Check same-incarnation proof with an expired canonical body and matching foreign rows with no enclosing-incarnation proof. Keep the original receipt, operation ID and expiry with no redispatch. Preserve first terminal backup and round deletion errors without proof. Retry with a prior private error containing no ticket ID, succeed, then purge. Repeat for a project-authorized selected-file preview with a foreign-project purge and project-scoped control. Check private removal scope. Refuse a previously unapplied imported retention answer after destination rebind and apply the fresh signed control. Check zero/fractional wait, token remint, legacy UUIDs, protected scrub, preview archive and undo, purge tombstone, portable export and historical re-export/rollback. |
| 4A/4B object integration | Verify exact range and lengths, expiry at edge/deadline, policy edit between schedule pages, new hold on apply, check racing cleanup and backup racing pre-admitted removal. Revoke project grant and issuer after the first bytes in separate stalled-output cases. Check 64 KiB per transfer and 2 MiB overall. Saturate the 2-per-issuer limit with stalled replays and the 32-transfer limit across issuers. Check refusal before forwarding, API and revocation progress, recheck failure, and release only after both hop endings or deadline. Retire a generation observed by both a job and a page after the last pin is released. Verify backup reads, restore and proof refuse it, the old ordinal still fences repeat rearm, and one newer verified generation can rearm each eligible hold once. Refuse signed export and replay of operator recovery artifacts and download the corresponding portable manifest/parts. Check signer and edge credentials cannot read operator recovery. Restart after delete, exercise maximum live key and stalled protected Trash, and verify Garage release with prefix lifecycle and zero tag calls. |
| 7A move | Fixtures for all 64 registered families and exact cleanup/designation metadata. Carry 3A/3E order with a small internal inbox chunk. Verify historical scopes and unavailable-root recovery refusal. Import a settled media deletion with no source round row or same-ID ticket. Check the derived tombstone, stable receipt and descriptor order, scoped deletion read, exact original replay and later retirement. Refuse a capture of an unfinished graph with staged pages before the parent and a separate deleting parent. Verify no target projection or invented parent. Carry consumed/unconsumed copy-retry controls and show imported source watermarks give no proof. Publish a newer verified target generation and rearm each eligible hold once. Import a first interruption without a slot and a later interruption with an older slot. Check independent expiry, original scope and fenced readmission. Reconcile an exact source-incarnation backup receipt, including an expired canonical body, and reject matching foreign rows with no dispatch. Exercise imported backup consent, descriptor-relative reads with a symlinked ancestor and replaced component, deleted event tail, owner/worker rebound successes, expired/unsupported digests, unrelated caller, lost provider result, lost semantic reply, promotion crash and source restart. Inspect event/journal/parts/portable and protected backup fixtures with synthetic capability markers. |

For a mismatch record the actual/expected code and first divergent field under the
same initial state and called role. Rerun failed, inconclusive and materially
affected cases after a fix. Carry untouched evidence with source, producer,
target, fixture and candidate digest. No test double qualifies native, signed owner,
object serving-path or release behavior.
