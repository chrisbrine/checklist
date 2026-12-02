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
`src/<directory>/` paths. 2B owns the baseline migration at
`checklist-store/migrations/020000_baseline.sql`, copied from the schema contract.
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

## Base and core parity

| ID / effort | Implementation and owning paths | Merge dependencies | Gate and owned test entrypoint |
|---|---|---|---|
| 2A / high | Settings, TLS, health, metrics, framing and limits. `checklist-server/src/base/`, `checklist-api/src/base/`, `checklist-client/src/transport/`, root Cargo and toolchain. | 0b | `checklist-difftest/tests/server_base.rs`. Start over HTTPS on Linux/macOS. Check endpoint identity, private readiness, degraded state, aggregate input and per-hop memory. |
| 2B / xhigh | DDL/migration, auth-aware command store and current-incarnation admission proof gate, event window, promotion and worker fences. `checklist-store/src/{base,admission,events,queues}/` and baseline SQL. | 0b | `checklist-difftest/tests/store_admission.rs`. Test same-ID, operation restart/expiry, event allocation/retirement and external admission. Reject a switch missing a commit with a lost reply and a published watermark. Check lost-ID refusal after re-enrollment. |
| 2C / high | Garage adapter, signing and transfer edge. `checklist-objects/src/{backend,transfer_edge}/`, separate edge executable entry. Supply the audited client-facing proxy guard under `server/edge/caddy_guard/` with shared admission capacity and per-send revocation proof. | 0b and 1 | `checklist-difftest/tests/s3_backend.rs`. Garage with exact GET/PUT, shared capacity, byte and duration bounds, invalid header/method, immutable final locators and prefix-only lifecycle without tags. 8A qualifies the deployed guard. |
| 5A / xhigh | Key-bound pairing, trusted broker enroll/refresh, signed owner admission, primary/authority fencing. `{domain,store,api}/identity/`, with `checklist-store/migrations/020100_identity.sql` if needed. | 2A, 2B | `checklist-difftest/tests/identity.rs`. First machine challenge/finish, copied code with wrong key and two simultaneous finishes. Keep owner pairing, approved successor key, owner recovery, stale primary, grants and capability cases. |
| 3A0 / high | Thin real project settings slice. `{domain,store,api}/owner_settings_slice/` and its fixture fragment. Wire one owner-only `agent_rule_changes` save and worker settings read through production auth, domain and DB. No test-only authority. | 2A, 2B, 5A | `checklist-difftest/tests/owner_slice.rs`. Signed owner toggles the switch; a worker reads it and cannot write it. |
| 2D / high | Differential runner and isolated GUI capture. `checklist-difftest/src/`, `checklist-difftest/fixtures/schema.json`, `Tests/ChecklistDifferentialUITests/`, and synthetic-stage-only observation hook `Sources/ChecklistApp/Testing/DifferentialTrace.swift` plus its test-only transport hook. | 3A0 | `checklist-difftest/tests/harness.rs` plus suite `2D`. The first gate pairs a worker project-settings read and real Swift signed-GUI owner policy round trip with production-shaped Rust signed owner admission. Missing either fails. |
| 3A / high | Projects, statuses, Epics, ticket search/eligibility/list, relations and bulk. Reuse 3A0. `{domain,store,api}/projects/`, `{domain,store,api}/tickets/`, `checklist-store/migrations/030100_projects.sql`. | 2D | `checklist-difftest/tests/projects.rs`. Epics proof/concurrent reference, search/overview, localized counts, queue/Ready and taxonomy remap; affected two-sided `3A` cases before 3I promotion. |
| 3B / xhigh | Triage membership, interval/return primitives, orchestration and atomic transitions. `{domain,store,api}/triages/`, `checklist-store/migrations/030200_triages.sql`. | 3A | `checklist-difftest/tests/triages.rs`. Moves and atomic transition, unique orchestration and stable Epic with direct domain fixtures. Real claims and returns in 3I. |
| 3C / xhigh | Attempts, authority, reservations, takeover, handoff, children and closure domain reconciliation. `{domain,store,api}/authority/`, `checklist-store/migrations/030300_authority.sql`. | 3A, 3B | `checklist-difftest/tests/authority.rs`. Claim races, alias/sibling scope accounting, exact generation and recovery. Real provider evidence in 6A/6C. |
| 3D / xhigh | Submission, review targets/returns, findings and frozen batches. `{domain,store,api}/review/`, `checklist-store/migrations/030400_review.sql`. | 3C | `checklist-difftest/tests/review.rs`. Same-ticket targets, independent reviewer, correct returns and independent siblings. |
| 3E / high | Notes, owner requests/directions and durable deliveries. `{domain,store,api}/communication/`, `checklist-store/migrations/030500_communication.sql`. | 3C | `checklist-difftest/tests/communication.rs`. Exact recipient and participant generations, partial owner answer, durable unknown dispatch, no false acknowledgment. |
| 3F / high | Advisory health, history and SSE projections. `{domain,store,api}/activity/`, `checklist-store/migrations/030600_activity.sql`. | 3E | `checklist-difftest/tests/activity.rs`. Catch-up boundaries, backdated holes, designation-scope change and real holder/child/known-wait projections at 3I. |
| 3Ga / high | Media authoring, type/version/round records and reads. `{domain,store,api}/media_authoring/`, `checklist-store/migrations/030710_media_authoring.sql`. | 3A | `checklist-difftest/tests/media_authoring.rs`. Exact immutable heads, worker exposure, and scoped projections. |
| 3Gb / high | Media intake and publication. `{domain,store,api}/media_intake/`, `checklist-store/migrations/030720_media_intake.sql`. | 3Ga | `checklist-difftest/tests/media_intake.rs`. Frozen plans, bounded pages, selected-file fence and publish intent. Real bytes wait for 4A. |
| 3Gc / xhigh | Media decisions, rework links and deletion/receipts. `{domain,store,api}/media_decisions/`, `checklist-store/migrations/030840_media_decisions.sql`. | 3Gb, 3Ha | `checklist-difftest/tests/media_decisions.rs`. Exact approved targets, protected takes, deletion fence and retired terminal results. |
| 3Ha / xhigh | Logical ticket purge, receipt retirement and archive cleanup. `{domain,store,api}/retention_records/`, `checklist-store/migrations/030810_retention_records.sql`. | 3E | `checklist-difftest/tests/retention_records.rs`. Removal/receipt publication barriers, exact preview and cancel, tombstone and safe external originals. |
| 3Hb / xhigh | Retained backup/restore and protected receipts. `{domain,store,api}/backup_records/`, `checklist-store/migrations/030820_backup_records.sql`. | 3Ha, 5A | `checklist-difftest/tests/backup_records.rs`. Committed success versus stale failed backup metadata, first terminal error absent proof, hold/retention, rejection of imported rule consent and exact signed restore projection. 4B qualifies the real byte path. |
| 3Hc / high | Project transfer and inert import/export history. `{domain,store,api}/project_transfer/`, `checklist-store/migrations/030830_project_transfer.sql`. | 3Ha | `checklist-difftest/tests/project_transfer.rs`. Project import review, idempotency, re-export/rollback and no imported authority. |
| 3I / xhigh | Catalog/route and facade assembly, all phase-3 integrated parity. `checklist-api/src/registry/`, public registration roots, `checklist-difftest/tests/catalog.rs` and `checklist-difftest/tests/parity.rs`. | 3A–F, 3Ga–c, 3Ha–c, 4A, 4B, 5B | Run catalog role, hook and transport checks and all `3A`–`3H` integrated suites against real assembled services. Blocks core parity promotion. No mocks for claim, return, owner, delivery state or byte cases. |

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
| 5B / high | CLI/stdio MCP and host transport. `checklist-client/src/{commands,events,mcp}/`, `checklist-cli/src/{commands,shim,host}/`, CLI dispatch root. | 5A, 4A | `checklist-difftest/tests/client_protocol.rs`. Component route fragments for bootstrap/network loss and operation recovery. Check mint before first send and preserve the exact pair across retries. Full assembled dual MCP parity at 3I. |
| 5C / xhigh | Swift HTTPS, Keychain, signed pairing, SSE/ETag and transfers. `Sources/ChecklistApp/Remote/` and dedicated client transport/settings call sites. | 3I | Signed test app capture/answer/approve over the network, stale proof refusal and reconnect. Own `Tests/ChecklistRemoteClientTests/`. |
| 6A / xhigh | Isolated Claude/Codex CLI providers, host attestation and identity source. `checklist-cli/src/providers/{claude_cli,codex_cli}/`, `checklist-api/src/host_attestation/`. | 3I, 5B, 3C, 3D | `checklist-difftest/tests/native_cli.rs`. Real disposable container enroll/claim/submit for both pins through the assembled registry. Sibling/session-registry tampering and shared-host tests. Limits stay diagnostic-only. |
| 6B / high | Agents section and actual T3 Code identity mapping. `Sources/ChecklistApp/Agents/`, `checklist-cli/src/providers/t3/`. | 6A, 5C | `checklist-difftest/tests/native_t3.rs`. Two pinned real backing threads, forged browser identity, shared host and binding isolation. Verify truthful diagnostics when unsupported. |
| 6C / xhigh | Mac Codex desktop queue, Claude peer relay, replies and independent closure observations. `checklist-cli/src/providers/{codex_desktop,claude_desktop}/` and `checklist-api/src/desktop_observations/`. | 3I, 5B, 6A | `checklist-difftest/tests/native_desktop.rs`. Real scoped Codex queue and Claude relay traces from queued/pickup to exact reply/ack. Test each existing Codex freshness/queue/process/host gate and ineligible route. Test confirmed closure using both independent proofs, and unknown cases. |
| 6D / xhigh | Machine capture, workspace/symlink provenance and exact submit/review binding. `checklist-cli/src/source_capture/`, `checklist-api/src/source_capture/` and a review facade fragment. | 3I, 3D, 4A, 5B, 6A | `checklist-difftest/tests/native_capture.rs`. Actual dirty/untracked and link capture, scope refusal, verified upload bytes, and exact target digest consumed by assembled submit/review routes. |
| 6E / high | Codex native thread start/self-attach and app composer fallback. `checklist-cli/src/providers/codex_handoff/`, `Sources/ChecklistApp/NativeHandoff/`, `checklist-api/src/native_handoff/`. | 5C, 6C | `checklist-difftest/tests/native_handoff.rs`. Record the host-returned thread ID and successful self-attach. Test refusal/unavailable/failure, real composer preparation and separate owner Send; no implied claim. |
| 7Aa / xhigh | Read-only SQLite exporter and descriptors. `checklist-cli/src/move_tool/export/`, `checklist-difftest/fixtures/7Aa/`. No migration. | 3I | `checklist-difftest/tests/move_export.rs`. Every registered family, allocated event tail and safe descriptor/path fixture. |
| 7Ab / xhigh | Resumable destination DB/object import and verified identity linkage. `checklist-store/src/importer/`, `checklist-cli/src/move_tool/import/`, `checklist-store/migrations/070200_import.sql`. | 7Aa, 4B, 5A | `checklist-difftest/tests/move_import.rs`. Resume exact capture, conflicting digests/receipts, quarantined authority/effects and failed promotion. |
| 7Ac / xhigh | Independent verifier and exact owned-copy rehearsal hand-in. `checklist-difftest/src/move_verify/`, `checklist-difftest/fixtures/7Ac/` and rehearsal evidence. No migration. | 7Ab | `checklist-difftest/tests/move_verify.rs`, then measured owned-copy rehearsal with durable freeze/reset/rollback fault injection and exact file/DB digests. Reviewer reads both sides independently. |
| 8A / medium | Fleet, Garage pins, private Caddy route and log boundaries, Kuma and independent backup monitoring. `deploy/nalgrove/` until deployment authorization. | 6A–E, 7Ac | `checklist-difftest/tests/deployed_edge.rs` owned with 8A test hand-in. Qualify generated Client routes, private hook/operator ingress, portable/recovery separation, Caddy exact limits and mid-stream revocation at both hops, and one authorized operation. |
| 9A / xhigh | Independent security review. Own only approved review evidence. | 8A | Zero blockers against the exact immutable 9B candidate. Verify auth, leaks, effect recovery, transfer, backup and cutover boundaries. |
| 9B / high | Candidate builds, compatibility, memory and release receipts. Own designated release scripts and evidence. | 8A | Lockfile build, clippy, affected tests, static Linux/signed universal Mac checks and all applicable promotion gates on the immutable 9A candidate. If candidate changes, apply affected-case review and require agreement on the new candidate hash. |
| 10A / high | Authorized live move and cutoff proof. Own cutover evidence. | 9A and 9B pass same candidate, owner window | Verified freeze, promotion, first signed answer and eligible reconnect. Source stays fenced through restart. |
| 10B / high | Move the Swift package and related scripts to `apps/macos/`. | 10A | Signed app and remote lifecycle smoke with source bundle/store preserved. |

Advertise desktop and capture capabilities independently after their exact installed
traces qualify. Keep the documented native fallbacks when a real supported host is
unavailable. No phase-3 mock advances a provider or owner-channel gate. Packages 9A
and 9B can gather evidence concurrently. Both must approve the same candidate before
promotion.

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
