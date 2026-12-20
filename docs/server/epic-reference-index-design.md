# Epic and Structural Reference Index Redesign (CL-691 Batch B6 / Survey F5)

**Status:** Design proposal awaiting an explicit owner decision. No schema or contract change to `epic_incoming_refs` is implemented in this batch.

**Superseded in part (CL-712, 19 December 2026):** [reference-index-layout-study.md](reference-index-layout-study.md)
measured the layouts on a production-shaped PostgreSQL 19 corpus and proved them against the current
trigger. Its measurements replace the size, write and latency estimates of §3 and §6, and its
migration plan replaces §4. It recommends an exact layout (dictionary of target strings, bigint source
IDs, shared JSON key sets and B-tree edges in both directions) at 14.5% of the current size. Option B's
hashed GIN form was not built; its exact twin (dictionary IDs in a GIN array) slowed lookups 10–28×
after writes with the default pending list and raised update WAL 1.7–2.0× with `fastupdate = off`, and Option
B adds a recheck contract. Option C (dropping tokens) is not needed for the size goal and is not
recommended. §1 and §2 still apply.

**Scope & related tickets:** CL-691 (SQL survey finding F5), CL-532 (completion trigger timeout on `objects.retain_until` & strict reference-proof contract), CL-682 (purge history and receipt planning under `epic_reference_fence`), CL-693 (`070220` lifecycle masking), CL-696 / CL-698 (`070221` / `070223` GIN hashed-token index pattern on `storage_jobs` / `storage_job_items`), and CL-697 (20 s migration ceiling / async backup deploys).

---

## 1. Problem Statement & Production Evidence

In the 16 December 2026 read-only production survey (`checklist-postgres-1`, PostgreSQL 19.0, 27.3 GB total database), `checklist.epic_incoming_refs` is the single largest storage and write-amplification cost in the server:

| Metric | Production Value (16 Dec 2026) | Share / Note |
| --- | --- | --- |
| `epic_incoming_refs` row count | **31,278,532 rows** | ~55 tokens per indexed event/record |
| `epic_incoming_refs` total size | **16.82 GiB (17.6 GB)** | **~65 %** of the 27.3 GB database |
| — Heap | 4.79 GiB | Duplicate `(source_project_id, source_kind, source_id, target)` strings |
| — Unique source index (`source_project_id, source_kind, source_id, target`) | 7.33 GiB | 5.52 M lifetime scans (read on every row UPDATE diff) |
| — Target lookup index (`target, source_kind, source_id`) | 4.70 GiB | 1.59 M lifetime scans (read by deletion/purge proofs) |
| Cumulative index churn | 33.59 M inserts, 1.59 M deletes | Sample window: **312 ref inserts per 4 event inserts** |
| Trigger footprint | 34 indexed tables (`epic_ref_row`, 33 record tables + partitioned `events`) plus 27 lock-only retention tables | Every row write runs `to_jsonb(NEW)` + recursive JSONB tree walk in PL/pgSQL (`index_epic_reference_source`) |
| `epic_unproven_sources` | 76 rows (`payload_too_large` with non-null `source_project_id`) | 72 KiB |
| `retired_epic_targets` | 0 rows currently | 16 KiB |

### Why it grows to 55 rows per source (~550 bytes/token)

`index_epic_reference_source` (`070218_optimize_epic_reference_trigger.sql`) recursively extracts **every JSON object key and every string value** (`1..=512` UTF-8 bytes) from `to_jsonb(NEW)` plus detached `payload_id`/`form_payload_id` bodies and inserts one normalized heap row + two full-width B-tree entries per distinct token:

1. **Repeated schema column names:** Every table row emits all of its own column names (`id`, `project_id`, `revision`, `created_at`, `updated_at`, `state`, `kind`, `visibility`, `actor`, `details`, `payload`, `object_key`, `bucket`, `bucket_role`, `sha256`, `size`, etc.) — ~15–25 identical schema strings per row stored tens of millions of times.
2. **Low-cardinality enum/status/timestamp/hash/prose values:** Every enum (`"available"`, `"managed"`, `"project"`, `"task"`, `"succeeded"`), ISO-8601 timestamp, 64-hex SHA-256 digest, actor string, and short note/title string becomes an indexed row, even though none of them is an active reference target in any proof domain.
3. **Row-per-token storage amplification:** Storing one 150-byte heap tuple plus two 150–230-byte B-tree entries per token (~550 bytes/token) causes 31.3 M tokens to occupy 17.6 GB — inflating `pg_dump` duration (CL-697), backup size, shared-buffer pressure (256 MB `shared_buffers`), and `epic_reference_fence` hold times when scrubbing events (CL-682 observed 200 event scrubs dominating the remaining 0.23–0.77 s fenced hold time).
4. **Collation mismatch in existing trigger diff (CL-682 cause note):** Inside `index_epic_reference_source` (`070218`), the PL/pgSQL parameter `kind` evaluates with collation `"C"` while `epic_incoming_refs.source_kind` uses the database default collation. As measured in `/evidence/checklist/2026-12-15-nalgrove-cl-682-cause.md`, lookups on `epic_incoming_refs_source_project_id_source_kind_source_id__key` cannot bind `source_kind` as an Index Cond and instead rely on PG 19 index skip scans (`Filter: (source_kind = $1)`).

---

## 2. Invariants Any Redesign Must Preserve (CL-532 & CL-682)

Although named `epic_incoming_refs`, production code now relies on this index for **five distinct proof consumers** (plus the legacy move importer):

| # | Consumer | File | Exact Query & Contract |
| --- | --- | --- | --- |
| 1 | **Epic deletion & retired-target refusal** | `checklist-store-projects/src/epics/delete.rs:176-180`, `index_epic_reference_source:139` | Proves within **250 ms** that no record or event (outside the Epic's own row and ≤10,000 own history events) references the Epic ID or any of its history event IDs, and no `epic_unproven_sources` exist. After deletion, inserts retired IDs into `retired_epic_targets`; every future structural write must fail with `23503` if it names a retired target (except the `epic_deleted` event's own `payload.epic_id`, masked by `epic_reference_document`). |
| 2 | **Closed-ticket / owner purge event history (CL-682)** | `checklist-store-retention/src/retention_records/history_candidates.sql`, `purge/history.rs` | Under `epic_reference_fence FOR UPDATE`, finds all candidate `source_kind = 'event'` rows in `source_project_id = $1` naming any purged key (ticket ID, owned record IDs, preview aliases) plus `epic_unproven_sources`, then runs exact `history.sql` verification. Fails closed if any purged key is in `retired_epic_targets`. |
| 3 | **Ticket purge / archive exclusivity graph** | `checklist-store-retention/src/retention_records/purge_edges.sql`, `purge/graph.rs` | Finds all `source_kind = 'record'` rows (including foreign/projectless sources) naming any owned record ID or alias (`cleanup_previews.preview_id`) so shared records are never purged. |
| 4 | **Managed object retention & cleanup proof** | `checklist-store-retention/src/retention_records/objects.sql`, `040200_object_retention.sql` (`clear_object_reason`), `checklist-object-recovery/src/cleanup/schedule.sql` (set-based copy for clear schedules, CL-761), `checklist-store-operations/src/maintenance/clear_candidate.sql` (set-based copy for the automatic clear candidate, CL-772/CL-778) | Checks `source_kind = 'record'` for `target IN (o.id::text, o.object_key)` and (for archive cleanup) `target = a.id`. **Crucial:** targets include `o.object_key` (`projects/<p>/...`, not only UUIDs/entity IDs). |
| 5 | **Media round deletion proof** | `checklist-store-media-decisions/src/engine/deletion_edges.sql` | Checks `source_kind = 'record'` for `target IN (selected media/attachment/hold/job IDs)` plus `epic_unproven_sources`. |
| 6 | **Move import verification** | `checklist-store-records/src/importer/project.rs`, `move_verify/epic_references.py` | Populates and verifies structural proof rows for imported legacy Swift projects (which may carry non-UUID legacy string IDs up to 512 bytes). |

### Non-negotiable safety properties

1. **Exactness / zero false negatives:** Any candidate index **must** return a superset of every structural record or event containing a byte-exact (`COLLATE "C"`) JSON string value or object key matching any probed target. False positives are acceptable **only** if every consumer rechecks the exact document (as `job_edges.sql` and `history.sql` already do).
2. **Fail-closed on unproven / oversized documents:** Payloads over 2,000,000 UTF-8 bytes or with invalid/corrupt detached payloads must continue recording `epic_unproven_sources` (or an equivalent marker) and blocking Epic deletion / retention proofs until explicitly repaired or proved via streaming (`preview_refs::large_records`).
3. **Retired Epic enforcement:** Writing a row or event naming any `retired_epic_targets.target` must still raise `23503` synchronously in the writing transaction (under shared `epic_reference_fence`), and `epic_deleted` provenance masking (`epic_reference_document`) must remain intact.
4. **Transactional concurrency & CL-693 / CL-532 latency:** Routine ticket/object lifecycle updates (like setting `objects.retain_until` on Done, or updating numeric/boolean fields) must remain O(1) without touching the reference index (`070220` skip-unchanged behavior).
5. **CL-697 deploy & migration window:** Any production migration must not hold a multi-minute offline fence or exceed the 75 s `--migrate-only` / 20 s CL-697 migration target. Rebuilding 17.6 GB synchronously inside one migration transaction is **infeasible** and requires an online dual-write / phased cutover plan.

---

## 3. Design Options Evaluated

### Option A — Contract-Preserving Hygiene Only (No Index Rewrite)

Keep `epic_incoming_refs` as a normalized row-per-token table, fix the `source_kind` collation mismatch in `index_epic_reference_source`, and extend `070220`'s `masked` lifecycle-column list (`updated_at`, `last_seen`, `storage_order`, `write_xid`, etc.) where provably server-computed timestamps/counters outside the target domain.

- **Storage impact:** Minimal (~5–15 % reduction over time; existing 17.6 GB stays unless vacuum-full / repacked).
- **Write amplification:** Still ~35–50 index rows per event insert.
- **Proof completeness:** 100 % unchanged; zero contract risk.
- **Verdict:** Useful as a tiny low-risk interim step, **does not solve F5** (database remains >60 % `epic_incoming_refs` and grows ~20–30 GB/year).

### Option B — Per-Source Compact Hashed-Token Inverted Index (Recommended Architectural Direction)

Replace the 31.3 M-row normalized B-tree table with a **one-row-per-source GIN token-hash table** (the exact proven pattern already deployed in `070221` / `070223` for `storage_jobs` and `storage_job_items`, CL-696 / CL-698), combined with optional top-level column-name exclusion (see Owner Decision Q1 below):

```sql
CREATE TABLE checklist.structural_reference_docs (
    source_project_id entity_id,
    source_kind       text COLLATE "C" NOT NULL,   -- 'record' | 'event'
    source_table      text COLLATE "C" NOT NULL,   -- exact table name for exact recheck
    source_id         entity_id NOT NULL,
    token_hashes      bigint[] NOT NULL,           -- sorted DISTINCT hashtextextended(token COLLATE "C", 0)
    CONSTRAINT structural_reference_docs_pk
        UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id)
);

CREATE INDEX structural_reference_docs_gin_idx
    ON checklist.structural_reference_docs
    USING gin (token_hashes gin__int_ops /* or default array_ops */);
```

*(Alternatively, store a `bigint[]` GIN index directly or partition `structural_reference_docs` by `source_kind`, with a fast GIN index on `token_hashes` plus `source_project_id` via `btree_gin` or separate `events` vs `records` tables.)*

#### Why Option B is dramatically smaller and faster

1. **1 row per source instead of 55 rows per source:**
   - Instead of 31.3 M heap rows + two B-tree indexes (7.33 GiB + 4.70 GiB), PostgreSQL stores ~600 k–900 k source rows (~35× fewer tuples).
   - In a GIN index, **each distinct 8-byte token hash is stored ONCE** in the entry tree, with a compressed varbyte-encoded posting list of TIDs (~2–4 bytes per posting instead of ~550 bytes per B-tree row!).
   - Repeating `"created_at"` or `"project_id"` across 600 k events costs ~1.5 MB total in a GIN posting list instead of **~330 MB per repeated schema key** in B-tree!
2. **Projected footprint on current production (~900 k total structural rows + events):**
   - Heap (`structural_reference_docs`, TOAST-compressed `bigint[]`): ~180–350 MB.
   - Primary/unique index `(source_project_id, source_kind, source_id)`: ~60–90 MB.
   - GIN index on `token_hashes` (with `fastupdate = off` or tuned `gin_pending_list_limit` to prevent stall spikes): ~350–700 MB (and **< 150 MB** if combined with Option C token filtering!).
   - **Total: ~0.6–1.1 GiB vs 16.82 GiB today (~93–96 % storage reduction, reclaiming ~15.5–16 GiB!!).**
3. **Write amplification collapses from 55 B-tree row inserts/deletes to 1 row upsert:**
   - Each `INSERT` writes 1 row (no 55-row `FULL OUTER JOIN` diff!).
   - Each `UPDATE` that changes a token updates 1 row (and `070220` still skips unchanged token shapes completely).
   - `retired_epic_targets` check stays exact: `IF EXISTS (SELECT 1 FROM retired_epic_targets)` (usually 0 rows -> 1-page cached short-circuit!), check exact `tokens` against `retired_epic_targets` before hashing into `token_hashes`.
4. **Proof exactness (CL-532 & CL-682):**
   - `hashtextextended(token COLLATE "C", 0)` is a 64-bit hash: zero false negatives, collision rate < $10^{-12}$ per probe.
   - **Important:** Because a 64-bit hash can theoretically collide, every proof consumer that currently trusts a direct hit in `epic_incoming_refs` without re-reading the source document must either:
     - **Recheck exact tokens** on the tiny returned candidate set (typically 0–50 rows; `history.sql` already does this! `purge_edges.sql`, `objects.sql`, `epics/delete.rs`, and `deletion_edges.sql` would add an exact candidate recheck using `source_table` + `source_id`, OR store exact non-dictionary tokens alongside hashes — see hybrid variant below).
     - **CL-698 materialized-keys guard:** Every probe passes `reference_token_keys($targets)` through a `MATERIALIZED` CTE (proven in `070223`) so wide target sets (e.g., HEIR-813's 568 keys) never cause custom-plan selectivity blowups.
   - **Caveat on GIN posting lists for ubiquitous tokens:** If an attacker or legacy import ever probed a ubiquitous token like `"id"` or `"available"`, GIN would return hundreds of thousands of TIDs. Excluding non-target schema keys (Option C) eliminates that entirely.

### Option C — Token Domain Filtering (Prune Tokens Provably Outside Any Target Domain)

Restrict indexed tokens to strings that can **actually be probed** by any of the 5 consumers:

1. **Drop top-level SQL column names of `to_jsonb(row)`** (keys of the outer row object itself — e.g. `id`, `project_id`, `created_at`, `sha256`, `retain_until`, `storage_order`, `write_xid`), while keeping keys inside nested JSONB columns (`details`, `payload`, `form`) or filtering nested keys by the same target-shape rule.
   - Wait: verify whether any test or legacy record could ever have an Epic ID, event ID, task/record ID, preview alias, or object key equal to a SQL column name like `"created_at"` or `"state"`. In Checklist, newly minted IDs are UUIDs (or `KEY-123` / `KEY-E1` / `projects/...`), while legacy Swift imports (`docs/server/schema.md:312`) allow arbitrary `entity_id` strings (`1..512` bytes) unless constrained by an owner contract decision.
2. **Filter tokens by shape / active-namespace allowlist:**
   - **Variant C1 (Static shape filter):** Index only tokens matching valid reference shapes:
     - UUIDs (`^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$`)
     - Display keys (`^[A-Z][A-Z0-9_]*-(?:[ET])?[0-9]+$`)
     - Object keys (`^(?:projects|trash|portable|system)/`)
     - Optional legacy non-UUID IDs: track a tiny `legacy_non_uuid_target_ids` table populated at move-import time (or maintain a flag `has_legacy_non_uuid_ids` per installation). On UUID-only installations, 100 % of prose, timestamps, column names, enums, and 64-char SHA-256 hex strings are skipped at write time!
   - **Variant C2 (Explicit typed reference columns only):** Drop JSONB walking altogether and rely purely on normalized FK / reference columns plus explicit JSON reference paths.
     - **Risk with C2:** Violates current CL-532 / Swift-parity requirement that arbitrary free-form references inside `details` / `payload` / `form` JSONB (for example a note's `details` mentioning an Epic ID or an event payload naming a purged attachment ID in CL-682) are caught automatically even when new JSON fields are added later. **High regression risk for CL-532 and CL-682.**

### Option B + C1 Combined (Recommended Best-in-Class Solution)

Combining **Option B** (one-row-per-source hashed `bigint[]` GIN index) with **Option C1** (skipping top-level SQL column names + static reference-shape filtering, with a tiny `custom_target_ids` escape hatch for any legacy non-UUID entity IDs imported from Swift):

| Dimension | Current (`epic_incoming_refs`) | Option A (Hygiene) | Option B only (GIN, all tokens) | Option C1 only (B-tree, filtered) | **Option B + C1 (Recommended)** |
| --- | --- | --- | --- | --- | --- |
| Production size | 16.82 GiB (31.3 M rows) | ~15 GiB | ~0.7–1.1 GiB | ~1.5–2.5 GiB (~3–4 M rows) | **~150–350 MiB** (~98 % smaller!) |
| Tokens indexed per event | ~55 | ~40 | ~55 (1 row) | ~3–5 | **~3–5 (1 row)** |
| Write amplification / event | ~55 heap + ~110 B-tree entries | ~40 heap + ~80 B-tree | 1 heap + ~55 GIN postings | ~4 heap + ~8 B-tree | **1 heap + ~4 GIN postings** |
| Epic delete proof (< 250 ms) | Fast (~1–5 ms) | Fast | Fast (~1–5 ms + exact recheck) | Fast (< 1 ms) | **Fast (< 1 ms + exact recheck)** |
| CL-682 purge history proof | Exact | Exact | Exact (`history.sql` already rechecks) | Exact (for domain shapes + legacy set) | **Exact** |
| CL-532 arbitrary `details`/`payload` coverage | Full JSON walk | Full JSON walk | Full JSON walk | Full JSON walk (filtered to ID shapes + legacy set) | **Full JSON walk (filtered to ID shapes + legacy set)** |
| Handles `objects.object_key` (`projects/...`) | Yes | Yes | Yes | Yes (explicit prefix rule) | **Yes** |
| Handles legacy non-UUID Swift IDs | Yes (arbitrary `1..512` B) | Yes | Yes | Yes if `legacy_target_ids` set is checked | **Yes** (or unconditionally via Option B alone) |
| Requires owner contract decision? | — | Minor (`schema.md` masked cols) | **Yes** (hash-index + exact recheck contract) | **Yes** (narrowing `schema.md:312` token domain) | **Yes** (both) |

---

## 4. Phased Online Migration Plan (Respecting CL-697's 20 s Ceiling)

Because `epic_incoming_refs` is 16.82 GiB and `events` + structural tables contain ~900 k rows, **rebuilding the index inside a single blocking migration transaction is unacceptable** (it would violate both Fleet's 75 s `--migrate-only` timeout and CL-697's 20 s ceiling).

Any approved redesign (Option B or Option B + C1) must execute in **four bounded, zero-downtime phases**:

1. **Phase 1 — Additive schema + dual-write (migration time < 1 s):**
   - Create the new compact table (`structural_reference_docs` or filtered `epic_incoming_refs_v2`) without its GIN index yet, plus a backfill watermark table.
   - Update `maintain_epic_reference_row()` to dual-write new mutations (taking the existing shared `epic_reference_fence`), keeping `epic_incoming_refs` authoritative for reads.
2. **Phase 2 — Background chunked backfill (online, zero fence starvation):**
   - A leased maintenance worker (or operator backfill command) populates the new table in bounded batches (e.g., 2,000 rows/tx, pausing when host iowait rises), recording progress per table and per monthly `events` partition.
   - Build the GIN index with `CREATE INDEX CONCURRENTLY` outside any migration transaction once backfill completes.
3. **Phase 3 — Differential shadow verification (proven before cutover):**
   - Run an online verifier comparing `epic_incoming_refs` vs the new index across sampled Epic deletions, CL-682 purge history proofs, `purge_edges`, `objects.sql`, and `deletion_edges` (0 false negatives required).
   - Flip a persisted readiness flag (`structural_ref_v2_ready = true`) under exclusive `epic_reference_fence` once backfill catches up and shadow verification passes 100 %.
4. **Phase 4 — Cutover & reclaim (separate deploy after soak):**
   - Switch all 5 consumers (`epics/delete.rs`, `history_candidates.sql`, `purge_edges.sql`, `objects.sql`, `deletion_edges.sql`) + `move_verify` to the new index.
   - After a verified production soak and clean backup generation, stop writing `epic_incoming_refs` and drop the 16.82 GiB legacy table in a tiny (< 100 ms) migration (immediately reclaiming ~16 GiB of disk and cutting `pg_dump` size by ~60 %).

---

## 5. Exact Owner Decisions Needed Before Implementation

No code or migration for F5 should start until the owner decides the following four questions:

1. **Q1 — Token domain scope (`docs/server/schema.md:312`):**
   - May the structural reference index **exclude** tokens provably outside any real target ID or object-key domain — specifically: (a) top-level SQL column names from `to_jsonb(row)`, and (b) string values that are neither UUIDs, project display keys (`PREFIX-[ET]?N`), managed object keys (`projects/...`, `trash/...`), nor explicitly registered legacy Swift non-UUID IDs?
   - *Trade-off:* Answering **Yes (Option B + C1)** cuts storage by **~98 %** (~16.8 GiB → ~200–350 MiB) and write amplification by **~15×**. Answering **No (Option B only, keep arbitrary strings)** still cuts storage by **~93 %** (~16.8 GiB → ~0.7–1.1 GiB) and avoids any legacy-ID edge case, at slightly higher GIN maintenance cost.
2. **Q2 — Candidate-hash + exact-recheck architecture (Option B):**
   - Do you approve shifting structural reference proofs (`epics/delete.rs`, `purge_edges.sql`, `objects.sql`, `deletion_edges.sql`) to the CL-696/CL-698 two-stage model — fast 64-bit hashed GIN candidate lookup followed by exact source-document recheck — matching `job_edges.sql` and `history.sql`?
3. **Q3 — `events` vs `records` split:**
   - Should `source_kind = 'event'` and `source_kind = 'record'` live in separate tables (so retiring old monthly `events` partitions can drop or partition-detach their reference rows in O(1) without vacuum churn)? Recommended **Yes** — event retention aligns cleanly with monthly partitions.
4. **Q4 — Rollout timing relative to CL-697:**
   - Should Phase 1–4 run **after** CL-697 (async/incremental backups) lands, or as an immediate follow-up once CL-691 B1–B5 + B9 stabilize production I/O? Recommended **immediately after CL-697** (or Phase 1–2 in parallel) because dropping 16.8 GiB from PostgreSQL also shrinks base backups and `pg_dump` time by ~60 %.

---

## 6. Summary Recommendation

- **Recommended target:** **Option B + C1** (one-row-per-source hashed `bigint[]` GIN index split by `records` vs monthly-aligned `events`, excluding top-level SQL column names and non-reference prose/timestamps/enums while preserving an explicit allowlist for any non-UUID legacy Swift IDs and exact candidate recheck).
- **Safe fallback if owner wants zero token-domain change:** **Option B alone** (all tokens hashed into 1-row-per-source GIN with exact candidate recheck), which still reclaims **~15.5+ GiB** (~93 %) and drops per-event write amplification from 55 rows to 1 row without narrowing `docs/server/schema.md`'s arbitrary-token domain.
- **Immediate zero-decision hygiene (can fold into a small follow-up):** Fix the `source_kind` collation mismatch in `index_epic_reference_source` (`070218`).
