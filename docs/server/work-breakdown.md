# Packages for phases 2–10

Use the [server plan](plan.md) and the [differential test rules](difftest.md).
Component gates and an independent review must pass before each merge.
Integrated suites listed below block promotion, including the 3I parity milestone
and the final candidate. A test double can support a component gate. Cross-package
gates run with the actual merged services and enrolled or signed fixture paths.
Build from fixed warm workspaces. This plan gives no installation or deployment authority.

## Shared files and hand-in rules

Rust paths below are relative to `server/crates/` unless qualified. A component hands
in its implementation, the test entrypoint in its row, and generated schema/query
fragments if needed. `{domain,store,api}` expands to those three Checklist crates'
`src/<directory>/` paths. 2B owns the three baseline migrations in
`checklist-store-core/migrations/` (020000 through 020002), copied from the schema contract.
Each component's listed numbered migration is its sole optional delta. Already
applied SQL is immutable. 2B installs deltas in numeric order for integrated
qualification. A component check can apply its prerequisite fragments to a fresh
disposable database without advancing the shared migration ledger.
2B assembles SQLx offline metadata in `server/.sqlx/` against the merged schema.
2D owns the fixture schema and runner registration. 3I alone edits
`checklist-api/src/registry/mod.rs` and public facade/DTO registration roots for
domain, store and API. Each component supplies a separate registrar fragment and
local DTOs under its own path. 2A owns root Cargo dependencies/lockfile and tooling;
request dependency deltas there before locking a shared revision.

For component rows, run `cargo test --locked -p checklist-difftest --test <name>`
from `server/` using the specified `checklist-difftest/tests/<name>.rs`. The test
entrypoint drives the named concrete component or the isolated fixture identified in
the gate. Receipt evidence records the command, candidate hash, fixture digest, exact
outcome and paths changed. Fix blocking review findings before merge. Review does
not run production side effects. Carry valid evidence and rerun affected cases.

### PostgreSQL 19 migration equivalence

Run this check at L2 with fresh disposable databases. Use one PostgreSQL 19
server and matching `pg_dump` for every arm. Create the databases from the same
empty template with the same encoding, locale, owner, role grants and default
privileges. Use the same migration role in each database. Record the version,
database settings, input hashes and both candidate and control identities.

1. Read the control SQL from `server/crates/checklist-store/migrations/` at
   `efa9a1e9a6ceef390f5db3f1a14638fdcaee7772`, and the candidate SQL from
   `server/crates/checklist-store-core/migrations/` in the exact L2 tree.
   For the split-only arm, copy the candidate ledger and substitute the
   control's 040100 and 040300. Verify the first three candidate files recover
   the control's 020000 after removing exactly the first line of 020001 and
   020002. Each removed line must be `SET LOCAL search_path TO checklist, pg_catalog;`.
   The reassembled SHA-256 is
   `546e72797e72514ff0252fb02ae4f633f4de3443d0f60599669af007dbbfa41b`.
   Concatenate 060400 and 060401 unchanged and verify the original SHA-256
   `510fa928f0ce69a196e14d1d1fb691a4a288ccfab7a9282b16adf9f5bd7bb926`.
2. Use the workspace's SQLx version. Load each source directory with
   `sqlx::migrate::Migrator::new(path)`, set the migration table with
   `dangerous_set_table_name("public._sqlx_migrations")`, and call
   `run_direct(Some(version), &mut connection, false)` at the baseline cutoff
   (20000 for control, 20002 for split-only and candidate). Dump each database
   there, then resume each with `run_direct(None, &mut connection, false)`.
   SQLx applies one transaction per file. Read the candidate's ledger in
   numeric order with the following query and compare it to the embedded
   migrator's versions and checksums. The control omits 20001, 20002 and 60401.
   The row set must match, with every row successful.

   ```sql
   SELECT version, encode(checksum, 'hex'), success
   FROM public._sqlx_migrations ORDER BY version;
   ```

   The candidate's exact numeric order is
   `20000 20001 20002 20100 30100 30200 30300 30400 30500 30600 30710 30720
   30810 30820 30830 30840 30850 30860 40100 40200 40210 40300 60300 60400 60401 70200`.
   The candidate's embedded core migrator must produce this same ledger on a
   fresh database.
3. Also compare both raw fixture prefixes on fresh databases. For object
   lifecycle, apply 020000 (plus 020001 and 020002 in the split arms), 020100
   and 040100 in order, one transaction per file. For transfer-edge, apply
   020000 (plus its continuations), 020100, 030100, 040100 and 040200 in order
   in one transaction. Dump before fixture seed or service startup.
4. Dump each checkpoint with the same flags and fixed key while all writes
   are quiescent. Keep ownership and ACLs in the schema dump. Compare
   migration-created data separately from the SQLx ledger.

   ```sh
   pg_dump --dbname "$fixture_url" --schema-only --restrict-key=ChecklistMigrationL2 > "$label.schema.sql"
   pg_dump --dbname "$fixture_url" --data-only --exclude-table-data=public._sqlx_migrations \
     --restrict-key=ChecklistMigrationL2 > "$label.data.sql"
   ```

   Record SHA-256 and `diff -u` for each pair. Require byte equality between
   the control and split-only arms at baseline, full ledger and both raw
   prefixes. Between the split-only and candidate arms, require data equality
   everywhere. The 040100 fixture prefixes and full ledger allow only the
   changed body of `checklist.fence_object_copy()` and the addition of
   `checklist.enforce_object_copy_target`, including the helper's ownership
   and any required execution ACL. Require identical baseline dumps.
5. Compare the split-only and candidate triggers under the fixture's
   non-owner runtime role using the same signed authority and staged upload
   inputs. In both 040100 prefixes, a worker can dispatch and a reviewer-only
   grant cannot. On the full ledger, a reviewer with `review_evidence_add` can
   dispatch that upload. Assert equal outcomes and side effects for changed
   authority, a stale or removed ticket, a locked ticket or series, a changed
   head, and an unavailable head or admitted head removal. Compare SQLSTATEs,
   dispatch state, and whether the promotion watermark was marked. On the
   candidate, a direct invocation of the security-invoker helper outside a
   trigger must fail with 42501. Run the standalone lifecycle and Garage gates,
   the full-ledger review report case and the transfer and retention cases.

## Base and core parity

| ID / effort | Implementation and owning paths | Merge dependencies | Gate and owned test entrypoint |
|---|---|---|---|
| 2A / high | Settings, TLS, health, metrics, framing and limits. `checklist-server/src/base/`, `checklist-api/src/base/`, `checklist-client/src/transport/`, root Cargo and toolchain. | 0b | `checklist-difftest/tests/server_base.rs`. Start over HTTPS on Linux/macOS. Check endpoint identity, private readiness, degraded state, aggregate input and per-hop memory. |
| 2B / xhigh | DDL/migration, auth-aware command store and current-incarnation admission proof gate, event window, promotion and worker fences. `checklist-store/src/{base,admission,events,queues}/` and baseline SQL. | 0b | `checklist-difftest/tests/store_admission.rs`. Test same-ID, operation restart/expiry, event allocation/retirement and external admission. Reject a switch missing a commit with a lost reply and a published watermark. Check lost-ID refusal after re-enrollment. |
| 2C / high | Garage adapter, signing and transfer edge. `checklist-objects/src/{backend,transfer_edge}/`, separate edge executable entry. Supply the audited client-facing proxy guard under `server/edge/caddy_guard/` with shared admission capacity and per-send revocation proof. | 0b and 1 | `checklist-difftest/tests/s3_backend.rs`. Garage with exact GET/PUT, shared capacity, byte and duration bounds, invalid header/method, immutable final locators and prefix-only lifecycle without tags. 8A qualifies the deployed guard. |
| 5A / xhigh | Key-bound pairing, trusted broker enroll/refresh, signed owner admission, primary/authority fencing. `{domain,store,api}/identity/`, with `checklist-store-core/migrations/020100_identity.sql` if needed. | 2A, 2B | `checklist-difftest/tests/identity.rs`. First machine challenge/finish, copied code with wrong key and two simultaneous finishes. Keep owner pairing, approved successor key, owner recovery, stale primary, grants and capability cases. |
| 3A0 / high | Thin real project settings slice. `{domain,store,api}/owner_settings_slice/` and its fixture fragment. Wire one owner-only `agent_rule_changes` save and worker settings read through production auth, domain and DB. No test-only authority. | 2A, 2B, 5A | `checklist-difftest/tests/owner_slice.rs`. Signed owner toggles the switch; a worker reads it and cannot write it. |
| 2D / high | Differential runner and in-process Swift reference. `checklist-difftest/src/`, `checklist-difftest/fixtures/schema.json`, and `Tests/ChecklistDifferentialReferenceTests/`. | 3A0 | `checklist-difftest/tests/harness.rs` plus suite `2D`. The gate compares a worker settings read and owner policy save/readback from ChecklistCore in a temporary store with the Rust signed owner route. Missing either fails. |
| 3A / high | Projects, statuses, Epics, ticket search/eligibility/list, relations and bulk. Reuse 3A0. `{domain,store,api}/projects/`, `{domain,store,api}/tickets/`, `checklist-store-core/migrations/030100_projects.sql`. | 2D | `checklist-difftest/tests/projects.rs`. Epics proof/concurrent reference, search/overview, localized counts, queue/Ready and taxonomy remap; affected two-sided `3A` cases before 3I promotion. |
| 3B / xhigh | Triage membership, interval/return primitives, orchestration and atomic transitions. `{domain,store,api}/triages/`, `checklist-store-core/migrations/030200_triages.sql`. | 3A | `checklist-difftest/tests/triages.rs`. Moves and atomic transition, unique orchestration and stable Epic with direct domain fixtures. Real claims and returns in 3I. |
| 3C / xhigh | Attempts, authority, reservations, takeover, handoff, children and closure domain reconciliation. `{domain,store,api}/authority/`, `checklist-store-core/migrations/030300_authority.sql`. | 3A, 3B | `checklist-difftest/tests/authority.rs`. Claim races, alias/sibling scope accounting, exact generation and recovery. Real provider evidence in 6A/6C. |
| 3D / xhigh | Submission, review targets/returns, findings and frozen batches. `{domain,store,api}/review/`, `checklist-store-core/migrations/030400_review.sql`. | 3C | `checklist-difftest/tests/review.rs`. Same-ticket targets, independent reviewer, correct returns and independent siblings. |
| 3E / high | Notes, owner requests/directions and durable deliveries. `{domain,store,api}/communication/`, `checklist-store-core/migrations/030500_communication.sql`. | 3C | `checklist-difftest/tests/communication.rs`. Exact recipient and participant generations, partial owner answer, durable unknown dispatch, no false acknowledgment. |
| 3F / high | Advisory health, history and SSE projections. `{domain,store,api}/activity/`, `checklist-store-core/migrations/030600_activity.sql`. | 3E | `checklist-difftest/tests/activity.rs`. Catch-up boundaries, backdated holes, designation-scope change and real holder/child/known-wait projections at 3I. |
| 3Ga / high | Media authoring, type/version/round records and reads. `{domain,store,api}/media_authoring/`, `checklist-store-core/migrations/030710_media_authoring.sql`. | 3A | `checklist-difftest/tests/media_authoring.rs`. Exact immutable heads, worker exposure, and scoped projections. |
| 3Gb / high | Media intake and publication. `{domain,store,api}/media_intake/`, `checklist-store-core/migrations/030720_media_intake.sql`. | 3Ga | `checklist-difftest/tests/media_intake.rs`. Frozen plans, bounded pages, selected-file fence and publish intent. Real bytes wait for 4A. |
| 3Gc / xhigh | Media decisions, rework links and deletion/receipts. `{domain,store,api}/media_decisions/`, `checklist-store-core/migrations/030840_media_decisions.sql`. | 3Gb, 3Ha | `checklist-difftest/tests/media_decisions.rs`. Exact approved targets, protected takes, deletion fence and retired terminal results. |
| 3Ha / xhigh | Logical ticket purge, receipt retirement and archive cleanup. `{domain,store,api}/retention_records/`, `checklist-store-core/migrations/030810_retention_records.sql`. | 3E | `checklist-difftest/tests/retention_records.rs`. Removal/receipt publication barriers, exact preview and cancel, tombstone and safe external originals. |
| 3Hb / xhigh | Retained backup/restore and protected receipts. `{domain,store,api}/backup_records/`, `checklist-store-core/migrations/030820_backup_records.sql`. | 3Ha, 5A | `checklist-difftest/tests/backup_records.rs`. Committed success versus stale failed backup metadata, first terminal error absent proof, hold/retention, rejection of imported rule consent and exact signed restore projection. 4B qualifies the real byte path. |
| 3Hc / high | Project transfer and inert import/export history. `{domain,store,api}/project_transfer/`, `checklist-store-core/migrations/030830_project_transfer.sql`. | 3Ha | `checklist-difftest/tests/project_transfer.rs`. Project import review, idempotency, re-export/rollback and no imported authority. |
| 3I / xhigh | Catalog/route and facade assembly, all phase-3 integrated parity. `checklist-api/src/registry/`, public registration roots, `checklist-difftest/tests/catalog.rs` and the four `checklist-difftest/tests/parity_{communication,media,storage,workflow}.rs` roots. | 3A–F, 3Ga–c, 3Ha–c, 4A, 4B, 5B | Run catalog role, hook and transport checks and all `3A`–`3H` integrated suites against real assembled services. Blocks core parity promotion. No mocks for claim, return, owner, delivery state or byte cases. |

Component implementation can overlap across disjoint paths after agreeing on
facades. A dependency in the table is a merge edge. For example 3B can build a
component fixture independently of 3C, and 3E can develop against the 3C interface
before merging. 3I is the first gate requiring every real component together.
Route tests before 3I use owning fragments without editing the shared registry.
Both 6A and 6D require 3I for the native gates. Isolated attestation or capture
component checks can run earlier against their own fixtures.

## Objects, clients, native adapters and rollout

| ID / effort | Implementation and owning paths | Merge dependencies | Gate and owned test entrypoint |
|---|---|---|---|
| 4A / high | Versioned uploads/reads, holds and exact transfer. `checklist-objects/src/{versions,uploads,reads}/`, `checklist-api/src/object_routes/`. | 2B, 2C, 3A, 5A | `checklist-difftest/tests/object_lifecycle.rs`. Verify bytes, exact key, range, expiry and per-send authority checks, replay and publisher race. |
| 4B / high | Exact schedules, cleanup, backup capture/proof, typed portable export and Trash. `checklist-objects/src/{cleanup,backups}/`, `checklist-api/src/object_retention/`. | 3Hb, 4A | `checklist-difftest/tests/object_retention.rs`. Compare reviewed and actual sets, check holds, pre-admitted removal vs snapshot, restart before reconciliation, long-stalled Trash and portable/recovery isolation. |
| 5B / high | Shared Rust client, CLI, stdio shim, machine host and Mac templates. `checklist-client/src/{commands,events,mcp}/`, `checklist-cli/src/{commands,shim,host}/`, CLI dispatch root and `deploy/clients/macos/`. | 5A, 4A | `checklist-difftest/tests/client_protocol.rs`. Check TLS and origin isolation, broker bootstrap, network loss, same-admission recovery and exact worker `message_send` with and without a ticket. 3I covers assembled MCP parity. |
| 5C / xhigh | Signed remote Mac client. See [macOS app packages](#macos-app-packages). | 3I, 5B | Apply the signed client gate below. |
| 6A / xhigh | Host attestation and isolated Claude/Codex CLI providers. `checklist-cli/src/providers/{claude_cli,codex_cli}/` and `checklist-api/src/host_attestation/`. | 3I, 5B, 3C, 3D | `checklist-difftest/tests/native_cli.rs`. At both pins enroll, claim and submit in disposable containers. Refuse sibling and registry tampering. Verify an unisolated shared host stays diagnostic-only. Reuse this broker boundary in 6B. |
| 6B / high | Owner Agents roster and notes, plus T3 identity, Start, Open and gated relay. See [macOS app packages](#macos-app-packages) and the [adapter](api.md#t3-code-host-adapter). | 6A, 5C, 5D, 5E | Apply the assembled Agents and pinned T3 gates below. |
| 6C / xhigh | Mac Codex desktop queue, Claude peer relay, replies and independent closure observations. `checklist-cli/src/providers/{codex_desktop,claude_desktop}/` and `checklist-api/src/desktop_observations/`. | 3I, 5B, 6A | `checklist-difftest/tests/native_desktop.rs`. Real scoped Codex queue and Claude relay traces from queued/pickup to exact reply/ack. Test each existing Codex freshness/queue/process/host gate and ineligible route. Test confirmed closure using both independent proofs, and unknown cases. |
| 6D / xhigh | Machine capture, workspace/symlink provenance and exact submit/review binding. `checklist-cli/src/source_capture/`, `checklist-api/src/source_capture/` and a review facade fragment. | 3I, 3D, 4A, 5B, 6A | `checklist-difftest/tests/native_capture.rs`. Actual dirty/untracked and link capture, scope refusal, verified upload bytes, and exact target digest consumed by assembled submit/review routes. |
| 6E / high | Codex thread start, self-attach and ticket composer fallback. `checklist-cli/src/providers/codex_handoff/` and `checklist-api/src/native_handoff/`. | 5D, 6C | `checklist-difftest/tests/native_handoff.rs`. Record real host identity and self-attach. Show refused, unavailable and failed states with the existing fallback. Neither path gives a claim. |
| 7Aa / xhigh | Read-only SQLite exporter and descriptors. `checklist-cli/src/move_tool/export/`, `checklist-difftest/fixtures/7Aa/`. No migration. | 3I | `checklist-difftest/tests/move_export.rs`. Every registered family, allocated event tail and safe descriptor/path fixture. |
| 7Ab / xhigh | Resumable destination DB/object import and verified identity linkage. `checklist-store/src/importer/`, `checklist-cli/src/move_tool/import/`, `checklist-store-core/migrations/070200_import.sql`. | 7Aa, 4B, 5A | `checklist-difftest/tests/move_import.rs`. Resume exact capture, conflicting digests/receipts, quarantined authority/effects and failed promotion. |
| 7Ac / xhigh | Independent verifier and exact owned-copy rehearsal hand-in. `checklist-difftest/src/move_verify/`, `checklist-difftest/fixtures/7Ac/` and rehearsal evidence. No migration. | 7Ab | `checklist-difftest/tests/move_verify.rs`, then measured owned-copy rehearsal with durable freeze/reset/rollback fault injection and exact file/DB digests. Reviewer reads both sides independently. |
| 8A / medium | Fleet, Garage pins, private Caddy route and log boundaries, Kuma and backup monitoring. `deploy/nalgrove/` until deployment authorization. The Fleet guard verifies and passes the HDD backup root `/mnt/pool/backups/checklist` as fd 3. Require the worker readiness marker before accepting startup. Create the mode-0600 X25519 `age` identity and mount it only in the recovery worker. Backrest's encrypted nightly `/srv/appdata` snapshot covers configuration and the identity. No continuous WAL archive or off-box copy. | 6A–E, 7Ac | `checklist-difftest/tests/deployed_edge.rs` owned with 8A test hand-in. Verify separate backup drives and worker-only mounts. Mask the backup path in Homepage and Beszel, verify the root holds only encrypted artifacts, and confirm stock `age -d` recovery. Qualify generated Client routes, private hook/operator ingress, portable/recovery separation, Caddy exact limits and mid-stream revocation at both hops, and one authorized operation. Require Garage `RUST_LOG=off` and raw URI tracing disabled. After allowed and refused presigned transfers, check Caddy, edge and Garage logs and configured trace sinks for zero signed-query signature markers. Emit counts only. |
| 9A / xhigh | Independent security review. Own only approved review evidence. | 8A, proof-owner | Zero blockers against the exact immutable 9B candidate. Verify auth, leaks, effect recovery, transfer, backup and cutover boundaries. |
| 9B / high | Candidate builds, compatibility, memory and release receipts. Own designated release scripts and evidence. | 8A, proof-owner | Lockfile build, clippy, affected tests, static Linux/signed universal Mac checks and all applicable promotion gates on the immutable 9A candidate. If candidate changes, apply affected-case review and require agreement on the new candidate hash. |
| 10A / high | Authorized live move and cutoff proof. Own cutover evidence. | 9A and 9B pass same candidate, owner window | Verified freeze, promotion, first signed answer and eligible reconnect. Source stays fenced through restart. |
| 10B / high | Retire the root app from production build entry points after the verified switch to `apps/macos/`. Own the client retirement and rollback receipts. | 10A | Remote lifecycle smoke using the exact signed candidate. Preserve the replaced bundle, fenced source store and legacy differential harness. |

Advertise desktop and capture capabilities independently after their exact installed
traces qualify. Keep the documented native fallbacks when a real supported host is
unavailable. No phase-3 mock advances a provider or owner-channel gate. Packages 9A
and 9B can gather evidence concurrently. Both must approve the same candidate before
promotion.

### Conversation proof fix runs

Apply the [conversation binding contract](auth.md#machines-and-sessions) and
[owner decision 17](plan.md). Run the shared fixtures before real provider
cases. Record per pinned route whether it qualifies for native delivery,
requires a provider change, or uses app-level authenticated MCP pickup
through an independently verified launch. Use diagnostics only when the broker
cannot verify an isolated conversation.

| Run / estimate | Implementation and owning paths | Dependencies | Discovery gate or planned case |
|---|---|---|---|
| proof-discovery / read only | Record exact installed versions, protected launch evidence, channel ownership and queue evidence. | Conversation proof contract for the qualification decision | Claude Desktop needs a protected per-conversation launch record, isolated stdio and an exact relay peer. Codex app needs a provider-owned thread-to-MCP-child emitter, an isolated endpoint and evidence that bounds queue lifetime and guards against competing input. Discover protected CLI startup frames and supervisor-owned input at both pins. Stock T3 needs a protected environment/thread-to-provider/shim mapping and race-safe queue admission across senders. |
| proof-shared / 1–2 days | Reuse the enrollment transaction and machine attestor. Adapt `checklist-domain/src/identity/binding.rs`, `checklist-api-http/src/identity/dispatch.rs`, `checklist-store-runtime/src/identity/broker.rs` and `checklist-client/src/mcp/channel.rs`. | Conversation proof contract and mac-core-fix1 descriptor and post-ack guards | `checklist-difftest/tests/client_protocol.rs`. Cover `exact_recipient`, `wrong_peer_or_thread`, `copied_challenge` from prompt, queue and transcript, `expiry_replay_race`, bad route/grant, `shared_descriptor` at accept, handoff, re-exec, renewal and dispatch including failed inventories and transfer between checks, `pid_reuse`, `renew_reconnect`, `eof_before_retry`, `revoked_before_retry`, `unknown_keeps_command_id`, `queue_race_and_stale_effect`, `eof_is_not_closure` and `reported_location_is_display_only`. |
| proof-mac / 1–2 days per provider | Add discovered routes in `checklist-cli-native/src/mac_supervisor/provider.rs` and provider submodules. Reuse `ProviderLaunchProof::verify_isolated_launch` at each recheck and adapt `providers/{claude_desktop,codex_desktop}/`. Keep `Refuse` for missing evidence. | proof-shared and relevant proof-discovery gates, 6C | Fixtures in `checklist-difftest/tests/{mac_supervisor,native_desktop}.rs`. Real `claude_desktop_exact_peer` and `codex_app_exact_child` require their respective discovery evidence. Where available, the 6E Codex composer with owner Send remains a handoff fallback. |
| proof-cli-t3 / 1 day CLI, 1–2 days T3 discovery and fixtures | Reuse `checklist-cli-native/src/providers/{claude_cli,codex_cli}/` and `checklist-store-agent-service/src/agents/t3/`. Keep stock T3 and use 6A pickup where native input cannot qualify. Estimates exclude upstream changes. | proof-shared and relevant proof-discovery gates, 6A and 6B | Real `claude_cli_protected_init` checks the assigned session and its isolated shim. `codex_cli_start_resume_and_exec` checks the supervised app-server start/resume binding and separately checks protected `thread.started` on an approved exec. Completed exec supplies no reusable input. Use `checklist-difftest/tests/{native_cli,native_t3}.rs` for the CLI and T3 gates. Real `t3_nalgrove_claude_roundtrip`, `t3_nalgrove_codex_roundtrip` and `t3_linked_environment_wrong_target` check exact provider binding and cross-environment refusal when the route qualifies. Keep Start in T3 and Open in T3 off under plan item 16. |
| proof-owner / 0.5–1 day | Owner proof and location in `apps/macos/Sources/ChecklistApp/Agents/`, client setup in `deploy/clients/macos/` and related server docs. Carry 5B/5C signing and origin checks, 6C exact delivery and closure, 6D workspace capture and 6E handoff proof. | proof-mac and proof-cli-t3 route decisions, 5C, 6C–6E | On the signed candidate, compare the recorded binding with the owner's proof method, verified location and exact receipt states, or verify the stated fallback. Require 9A and 9B on the same candidate before 10A reconnect. |

Use one target and one sibling in each disposable real test profile. Record
the exact pin, transport receipt and MCP reply without proof material. Verify
one enrollment, scoped pickup where applicable, and the owner-visible proof
method and location. Exercise idle and busy targets, pending work from
another sender, reconnect, native loss and stale queue effects. The owner
authorized short real conversations through the signed-in Codex and Claude
Code CLIs on Nalgrove (3 December 2026, about 6:55 PM PDT). Use isolated test
infrastructure there and remove its containers, networks and volumes after
capturing evidence. Keep the production stack untouched.

## macOS app packages

Use the [client design and screen inventory](ui.md). All Swift implementation
and new Swift tests for the remote app live under `apps/macos/` from 5C.
The repository root keeps the legacy app and service for the working
installation through phase 10 and their 2D/3I differential harness. Build and
stage the new package in its own fixed workspace with a persistent `.local/build`
lane. Reconcile the package layout in `plan.md` and `architecture.md` in the
next authorized contract edit. Fake transports cover cancellation, resource
limits and UI states. In phases 5–8 a separately signed development identity
and a disposable assembled server cover writes, auth and remote behavior.

| ID / effort | Implementation and owning paths | Merge dependencies | Gate and owned test entrypoint |
|---|---|---|---|
| 5C / xhigh | App package, Connection, HTTPS and staging. `apps/macos/Package.swift`, `Sources/ChecklistApp/{App,Connection,Transport}/`, `scripts/` and bundle metadata under `apps/macos/`. Own signing, private credential storage, command recovery, transfers and one SSE invalidation path. | 3I, 5B | `apps/macos/Tests/ChecklistTransportTests/` and signed stage smoke. Pair from a clean profile against the default and explicit origins. Refuse wrong CA/name/origin and invalid pairing proof. Check Secure Enclave, private credential files, presence-bound refresh, same-admission recovery, ETag isolation, transfer revocation and stale/replayed/reset stream behavior. |
| 5D / high | Ticket watching UI. `apps/macos/Sources/ChecklistApp/{Tickets,Epics,Evidence,ProjectInfo}/`. Own main navigation tabs, history, notes display and inspection. | 5C | `apps/macos/Tests/ChecklistWatchTests/`. Exercise cross-project and project paging, filters and search, status-only Active, retained Triage/batch history, stable Epic, Back/focus and exact attachment evidence including stale/refused paths. Test keyboard and large text at both specified sizes. |
| 5E / xhigh | Needs You, shared signed owner actions and notes. `apps/macos/Sources/ChecklistApp/{NeedsYou,OwnerActions}/`, plus bounded owner inbox fragments in `checklist-api/src/owner_inbox/` and `checklist-store/src/owner_inbox/`. Reuse the workspace read for existing callers. | 5C, 5D, 3I | `apps/macos/Tests/ChecklistOwnerActionsTests/` and `checklist-difftest/tests/owner_inbox.rs`. Check exact-target owner and media review, partial answers, `not_checked`, draft retention, grant approvals, `agent_rule_changes`, proof and revision refusals, requester delivery and protected provenance. Apply the Draft media gate below. |
| 6B / high | `apps/macos/Sources/ChecklistApp/Agents/`, ticket T3 actions, `checklist-api/src/agents/`, `checklist-store/src/agents/` and `checklist-cli/src/providers/t3/`. Use the existing owner composer, message writes, stream, host and receipt paths. | 6A, 5C, 5D, 5E | `apps/macos/Tests/ChecklistAgentsTests/` and `checklist-difftest/tests/{owner_agents,native_t3}.rs`. Apply the gates below. |
| 6E / high | Codex ticket fallback in `apps/macos/Sources/ChecklistApp/NativeHandoff/`. | 5D, 6C | `apps/macos/Tests/ChecklistNativeHandoffTests/`. Verify the prepared composer stays scoped to the ticket. Owner Send is a separate action and receipt. |

Swift source paths in 5C are relative to `apps/macos/`. 5C owns shared app
composition and adds integration points for the feature packages. 5E and 6B
hand in separate registrar fragments. The 3I registry owner wires the
follow-on entries and tests the exported Client allowlist. 6B's owner routes leave agent tool discovery unchanged. Each affected API contract, fixture and
release route listing ships with its owning package.

5E Draft media gate. In an `owner_only` project with `review_in_draft`, show
a ready Draft in Needs You and omit unready items. Keep the count consistent.
Verify the worker publish refusal and the successful owner path. Confirm the
displayed ready publication set and separate signed publication and decision
receipts. Refuse if the inspected Draft changes before publication or the
published decision target changes before decision. Drop the publication reply,
then recover the original receipt and resume on the published target without
republishing. Verify scope-bound context approval when required. Refuse agent
writes carrying owner provenance.

6B Agents gate. Use a signed app and assembled disposable server. Page
computers and exact sessions, including an unlinked computer and a retained
unmapped observation. A quiet current session stays current. Exercise
project filters, bounded responses, exact ticket links, stream reset and
scope revocation. Refuse worker and machine tokens on both owner reads.

Commit each received message kind across two projects with overlapping
ticket keys. Include another recipient on the same ticket, ticket-free
text, general pickup and a separate fenced copy. Show only recorded
recipient evidence and retained origin, including after exact pickup.
Open a long ticket-free message and compare its full plain text. Check
Done and canceled collapse, read-only History, and reopen on the same
group without a message write. Verify scoped updates on live stream and
replay, including receipt-only changes with the same project revision.

Send signed owner notes with and without a ticket. Refuse tampered proof,
changed recipient generation and a ticket closed before commit. Recover
one receipt from a lost reply. Verify worker MCP sends and protected owner
directions preserve their provenance and routing. Check pickup, queued,
relayed, refused, failed and uncertain receipts. Only an exact recipient
acknowledgment displays Received. Keep the assistant route disabled.

6B T3 gate. Use the pinned CLI, a disposable T3 environment and synthetic
Claude Code and Codex threads. Check version and shape refusal, the shared
shim, exact approved project/provider binding and sibling isolation. Refuse
a forged or copied thread ID and a valid T3 ID with no verified backing
conversation. A supported independently verified provider session can
use MCP when T3-specific binding fails.

Check the signed ticket start through the real machine host. Record the
returned ID, verify self-attachment and open the exact thread in the
paired web client. Test refusal for stale scopes and closed tickets, and
verify lost, refused, unavailable and malformed host results. Start and
open must leave the assignee, claims and Triage untouched. Recover a lost
reply without creating a second thread. If only the approved site is
available, the fallback opens that site and makes no thread claim.

Keep the machine and T3 project IDs fixed. In separate cases change the
approved environment, workspace, provider, provider instance or model after
the owner signs. Exercise each change before admission and after admission
but before launch. Verify refusal, zero T3 launches and zero prompt
dispatches. A new preview and signature can approve the changed target.

Before enabling relay, qualify idle and busy `t3 thread send` behavior,
non-interruption and both a prior Checklist item and an item from T3
itself. Refuse old or pre-activation notes, parallel sends, stale targets
and unresolved effects. Work health stays on pickup. Verify that a handoff
alone leaves the message unacknowledged. With the current CLI's incomplete
queue evidence, qualify the blocked relay and MCP pickup path and advertise
that limit.

5B ships just the scoped Mac entries and host template. At 8A use the pinned
qualification image, isolated broker and profiles, shared shim entry and
protected pairing path. Verify both T3 backing providers and standalone
containers discover Checklist and pass the scoped operation over Caddy.
Qualify Mac pre-setup with disposable profiles. Phase 10 activates the
qualified Fleet entry only in its approval window. Test restoring the
previous entry or its absence and verify discovery after restart.

9A and 9B client gates cover the exact immutable production-signed bundle.
9B runs it with its production ID and entitlements on an isolated supported
Mac or test account with no access to the working installation. Qualify pairing,
signing, private credential access and wrong-origin refusal. Record the workload and
physical-footprint gates on that bundle. Record and compare the 9A reviewed and
9B staged signed bundle digests. At 10A compare the installed digest with both
before the first production write. Use the matching bundle with the approved
Mac provider entries and separately enrolled host. 10B retires old production
entry points after the first answer and native reconnect. Keep the rollback
bundle and previous profile entries until the installed checks pass.

## Carried contract items (orchestrator, 1 December 2026)

These findings stayed open after four contract review rounds. Under the owner's rule for
stubborn sub-cases, they move from the contract gate to the acceptance gate of the package
that owns them. That package's review fails while any of them stays open. Source:
`.local/server/reports/review-0a-4.md`.

| Item | Owning package | Required result |
|---|---|---|
| R1: the move has no transform for legacy backup commit proof | 7Aa, 7Ab | Specify and test the export and import transform for legacy backup commit proof; 7Ac verifies it against the owned copy |
| R2: a typed interruption can lack its required command parent on move | 7Ab | Import creates or links the command parent, or refuses with a typed reason; 7Ac counts each case |
| R5: the settled graph transform drops the kept-attachment audit pages | 7Aa, 7Ab | Export and import keep the kept-attachment audit pages; 7Ac verifies counts and hashes |
| B2 follow-on (should-fix): one canonical fresh UUID spelling at proof verification and lookup | 2B | Normalize at every proof write and lookup; test mixed-case and braced input |
| R8 follow-on (should-fix): order for retiring released pin rows and proof rows | 4B | State and test the retirement order |
| 0c recheck R1 (blocking for 5E): the first owner decision on a ready media Draft can publish under a migrated basis the owner did not confirm (`.local/server/reports/review-0c-2.md`) | 5E | Resolve pending context through an exact signed reconciliation before the preview refresh, or preview the migrated result and require the confirmed post-migration bases in the publication transaction, for every item in the set. Tests: owner-only project with a ready Draft and retained context attention; changed unconfirmed bases leave publication untouched; the confirmed path reaches a decision; replay after a lost publication reply reuses the committed targets without a second publication |
| 3Ha follow-up: removed the temporary purge guard. Retained previews protect their exact inline and detached references across projects, including transitive dependencies. Purge and routine retirement remove only exclusive rows. | 3Ha-2 done (before 3I) | 24 PostgreSQL cases and four paired Swift scenarios passed. Based on 3Ha commit `4feac0b`. Verified hand-in SHA-256 `44d1cd6f09b63d058a53225f926ce149c305bc33e6c046d4e904f5e573b2d0ef`. Commit pending with the orchestrator. |

## Simplification decisions (orchestrator, 1 December 2026)

From `.local/server/reports/0e.md` ("Whole-contract candidates"), under the owner's "easy and
minimal" direction. The owning package records its measurement and the result of each applicable
correctness gate.

| Decision | Owning package |
|---|---|
| Same-incarnation failover is out of the first deployment (one node). Keep refusal, fenced new-incarnation recovery, lost-reply and unknown-effect quarantine tests. | 2B follow-on, 9B |
| Keep the bounded decoded record cache with PostgreSQL `LISTEN/NOTIFY` invalidation as specified in [Cache and memory](cache.md). Measure hit rate and the effect on view latency. Tune size within the specified bounds if needed. | 3I |
| Use one immutable clear-schedule manifest if it passes the correctness gate below. Otherwise use per-version rows. | 4B |
| Use an indexed same-namespace reservation scan under the storage fence if claim-lock time stays within target and the correctness gate below passes. Otherwise use the prefix-index table. | 3C |
| Keep eligible original bytes of old non-replayable storage-job and command bodies only in the verified retained source if the measured storage reduction and the archive correctness gate below support it. | 7Aa, 7Ab |

**4B clear schedule.** Prove the frozen set, bounded pages, signed schedule ID and
digest, and durable pin through terminal results. Interrupt and resume apply.
Recheck exact versions, revisions, dates, holds and eligibility. Verify every
per-item receipt and the actual removed sizes against the reviewed set. Check
policy edits between pages, holds and reopening before apply, and exclusion of
newly due versions. See
[Clear schedule](objects.md#clear-schedule).

**3C reservation scan.** Under one storage fence, prove exact-path, shared alias
and ancestor/descendant conflicts in both directions. Include competing writes
in different projects, unprovable alias or containment refusal, hash collisions
and component-boundary lookalikes. Preserve the active-row checks and Swift's
frozen batch and prefix exceptions. Verify that foreign conflicts reveal only
that a conflict exists. See [Physical reservations](schema.md#physical-reservations).

**7Aa and 7Ab body archive.** Before archiving, list exactly which original
bytes can live only in the archive. Keep the data needed for live scoped history,
receipts and replay fences in PostgreSQL. Prove every live receipt, replay fence and
backup dependency remains usable. Independently verify committed scoped history,
original receipt IDs and ordered media-delete first replies and descriptor pages,
including page generation and command lineage. Compare source and target counts
and hashes, test authorized receipt lookup and replay or retirement, and prove
an independent restore with the retained archive and required backups. See
[SQLite table and record mappings](data-mapping.md) and
[Stage and verify](migration.md#stage-and-verify).
