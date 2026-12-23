# Reference index layout study (CL-712)

**Status:** measured design decision, 19 December 2026. No production code, schema, migration or live
store changed. It supersedes the size and write estimates of
[epic-reference-index-design.md](epic-reference-index-design.md) §3 with measurements; that document's
invariants (§2) still apply.

**Decision:** replace `checklist.epic_incoming_refs` with layout **L3, shape-factored dictionary
edges**: exact target strings stored once, a bigint per source, each source's JSON key set stored
once per distinct set, and one B-tree edge row per remaining string value, indexed in both
directions. On a production-shaped corpus it is 85.5% smaller than the current table, writes 5.7
times less WAL per new source, and keeps every single-target and single-source lookup under 0.3 ms
at p99 (a 10,000-key Epic proof takes 0.12 s). It stays exact, so no consumer needs a hash recheck. The migration plan is in §6.

## 1. Production baseline (read-only, 19 December 2026)

Every figure below is an aggregate from `diagnose.sh db-inspect` (read-only session, 15 s per
statement, block samples only). No production row or ticket content left the server. Queries and
outputs: `/evidence/checklist/2026-12-19-nalgrove-cl-712/prod-stats/`.

| Fact | Value |
| --- | --- |
| `epic_incoming_refs` rows (reltuples) | 31,313,820 (ticket snapshot of 18 Dec: about 31.3 M) |
| Table + indexes | 17.99 GB (heap 5.09 GB, unique source index 7.86 GB, target index 5.02 GB) |
| Share of database | 60.6% of 29.69 GB (ticket snapshot of 18 Dec: 60.5% of 27 GB) |
| Bytes per edge | 574 |
| Indexed sources | ~1.2 M: 581,758 events + ~617,000 records in 33 tables (reltuples) |
| Edges per source | 23.1 (events), 27.9 (records), unbiased means of 400 sampled sources |
| Lifetime index churn | 34.33 M rows inserted, 1.60 M deleted |
| Top 100 targets (pg_stats MCV) | 72.7% of all rows; 88 of them snake_case identifiers |
| Token classes (1% block sample, 325,643 rows) | identifiers 69.9%, UUIDs 13.2%, long strings 5.4%, timestamps 4.2%, short strings 3.4%, SHA-256 hex 2.8%, object keys 0.7%, display keys 0.3% |
| Distinct targets | 38,425 in the 1% sample; ≤ 3.4 M estimated for the table (linear extrapolation of the 0.25% → 1% discovery rate, an upper bound) |
| JSON object keys | ~62% of all edges (per-family sample of up to 300 rows each, 18 families) |
| Distinct key sets | 1 per table at the top level; 1–114 per family including nested keys (in 300-row samples) |
| Settings | shared_buffers 256 MB, work_mem 4 MB, max_wal_size 1 GB, wal_compression lz4, gin_pending_list_limit 4 MB |

Two consequences drive the design. Most bytes repeat: the same few hundred column names and enum
values are stored, with a 60–120-byte source identity, in a heap row and two B-tree entries for every
source. And the planner misjudges wide probes: with ~1,280 estimated rows per key, a plan-only
EXPLAIN of the Epic deletion predicate (`delete.rs`) with absent keys picks a sequential scan of the
whole table at 568 keys and a full index-only scan at 2,000 and 10,000 keys (`q9_epic_plan.out`).

## 2. Layouts compared

All layouts keep `epic_unproven_sources`, `retired_epic_targets`, the `epic_reference_fence` and the
token walk of `index_epic_reference_source` (070218) and `maintain_epic_reference_row` (070220)
unchanged. Only the physical store of the edge set differs. Prototype SQL:
`server/crates/checklist-difftest/tests/reference_layout/`.

| Layout | Physical form | Target -> source | Source -> target |
| --- | --- | --- | --- |
| L0 current | one row per (project, kind, source_id, target) text tuple | B-tree (target, kind, source_id) | unique B-tree (project, kind, source_id, target) |
| L1 dictionary edges | `targets(id, target UNIQUE)`, `sources(id, project, kind, source_id)`, `edges(source, target)` bigint pairs | B-tree (target, source) | PK (source, target) |
| L2 dictionary arrays | `sources(..., targets bigint[])` sorted dictionary IDs | GIN (targets) | the row's array |
| L3 shape-factored edges | L1, plus `shapes(id, digest, keys bigint[])` and `shape_keys(shape, target)`; a source names its key set, and `edges` holds only values that are not keys of that source | B-tree on edges and on shape_keys, B-tree `sources(shape)` | PK (source, target) + the shape's keys |
| L4 shape-factored arrays | L2 with the same shapes; the array holds values only | GIN (targets) + shape B-trees | array + shape keys |

The hashed `bigint[]` GIN layout of the earlier proposal (Option B) was not built. L2 is the same
array-and-GIN shape with exact dictionary IDs instead of 64-bit hashes. Option B would drop the
dictionary (166 MiB at scale 0.25, about 0.7 GiB projected) but needs an exact recheck of every
candidate and has L2's GIN write and pending-list behavior. Partitioning by source kind was not
measured.

## 3. Method

- **Store.** Disposable container `checklist-p38-cl712-pg19` (postgres:19.0, 8 CPUs, 16 GB, data on
  disk), with production's settings above; root changes in
  `/evidence/nalgrove/2026-12-19-nalgrove-cl-712-bench-pg.md`.
- **Corpus.** `bench/corpus.py` builds synthetic token sets from the aggregates of §1 only: rows per
  family (reltuples), each family's top-level and nested key counts and key-set pool, its value class
  mix and lengths, project skew and null scope (0.05%). Value classes draw fresh strings or shared
  Zipf pools sized from the 0.25% → 1% distinct-discovery rate. Runs at scale 0.0625 (1.90 M edges)
  and 0.25 (7.23 M edges; ×4 = 28.9 M, 92% of production).
- **Corpus check** (`bench/validate_corpus.py`, the same aggregates on a 4.5% block sample of the
  scale 0.25 corpus, 321,423 rows, against production's 1% sample, 325,643 rows): top-100 targets
  74.2% (production 72.7%); identifiers 76.2% (69.9%) with 1,290 distinct (809); UUIDs 11.7% (13.2%);
  timestamps 4.8% (4.2%); 43,143 distinct targets (38,425); 83.9% of rows on targets seen more than
  10 times (82.5%); average widths source_id 57 (57), project 37 (37), target 19 (21). Known gap: the
  per-family sample walked row JSON only, not detached payload bodies, so SHA-256 hex (0.8% vs 2.8%)
  and long strings (3.4% vs 5.4%) are under-represented.
- **Load.** Set-based backfill in arrival order, 2,000 sources per transaction, indexes present (the
  production route of §6), then `VACUUM (ANALYZE)`. L0 rows come from the same corpus.
- **Writes.** Per-source calls inside one transaction after a `CHECKPOINT`, under
  `EXPLAIN (ANALYZE, BUFFERS, WAL)`: L0 runs the production `index_epic_reference_source`, the
  prototypes run `refproto.index_source`, which walks the same envelope. 1,000 never-loaded sources
  (insert), 1,000 records with 3 of their values replaced (update), 1,000 sources removed (delete).
  WAL bytes include full-page images (first touch after the checkpoint), so they are an upper bound.
- **Lookups.** Through each layout's `refs_to` / `refs_from`, cached plans in PL/pgSQL, second pass
  timed. Probe sets from the loaded L0 counts: 200 targets with 1–3 edges, 200 with 10–1,000,
  the 20 most common (with LIMIT 100), 5 batches of 568 targets, 200 sources (complete target set),
  and one 10,000-key Epic worst case. Pages: shared blocks touched under `EXPLAIN (ANALYZE, BUFFERS)`.
- **Memory.** Each phase's backend reads `/proc/self/status` (VmHWM, RssShmem, RssAnon) at its end.

## 4. Results

### Size

| Layout | Scale 0.0625 | Scale 0.25 | Bytes per edge | vs L0 | Projected for 31.31 M edges | Database share after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| L0 current | 956.4 MiB | 3,659.8 MiB | 530.7 | 100% | 15.48 GiB (production: 16.75 GiB) | 60.6% |
| L1 dictionary edges | 269.4 MiB | 1,023.7 MiB | 148.5 | 28.0% | 4.33–4.69 GiB | 30.1% |
| L2 dictionary arrays | 101.9 MiB | 377.6 MiB | 54.8 | 10.3% | 1.60–1.73 GiB | 13.7% |
| **L3 shape-factored edges** | 147.1 MiB | 529.8 MiB | 76.8 | **14.5%** | **2.24–2.42 GiB** | 18.2% |
| L4 shape-factored arrays | 93.6 MiB | 339.1 MiB | 49.2 | 9.3% | 1.43–1.55 GiB | 12.5% |

Projections: the lower bound is bytes per edge × 31,313,820; the upper bound is the ratio to L0 ×
production's 17.99 GB (the corpus L0 is 7.6% denser than production's, which carries 1.6 M deletes of
churn). The database share assumes the rest of the database is unchanged. The under-represented hex
and long strings (§3) would add at most about 0.4 GB to L3 if every one of them were a new dictionary
string (1.3 M × ~310 bytes; computed, not measured).

L3 at scale 0.25: `edges` 2,411,779 rows (102 MiB heap, 161 MiB indexes), `targets` 763,448 strings
(71 + 95 MiB), `sources` 298,397 (42 + 57 MiB), 435 shapes with 24,764 shape keys (3 MiB). Shapes
removed 67% of the edges (4,810,757 key edges in 7,230,648).

### Write amplification (scale 0.25, per source, after a checkpoint)

| Layout | Insert ms | Insert WAL | Insert pages dirtied | Update ms | Update WAL | Delete ms | Delete WAL |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| JSON walk only | 0.055 | — | — | 0.055 | — | — | — |
| L0 current | 1.411 | 110,798 B | 26.62 | 0.209 | 5,514 B | 0.045 | 3,340 B |
| L1 | 0.473 | 24,590 B | 5.54 | 0.338 | 7,972 B | 0.104 | 7,930 B |
| L2 (GIN fastupdate on) | 0.360 | 13,601 B | 3.34 | 0.423 | 10,852 B | 0.118 | 3,290 B |
| L2 (fastupdate off) | 0.587 | 20,563 B | 4.43 | 0.563 | 21,658 B | 0.058 | 3,290 B |
| **L3** | 0.619 | 19,572 B | 4.80 | 0.477 | 7,943 B | 0.127 | 7,050 B |
| L4 (GIN fastupdate on) | 0.376 | 13,556 B | 3.34 | 0.438 | 11,262 B | 0.051 | 3,988 B |
| L4 (fastupdate off) | 0.509 | 17,658 B | 4.18 | 0.495 | 18,722 B | 0.054 | 3,994 B |

A new source writes 26 to 27 random B-tree leaf pages in L0 and 3 to 6 in the compact layouts. An
update that changes 3 of ~30 tokens costs L3 1.4 times L0's WAL (dictionary rows for new strings),
and a delete 2.1 times (a source row and its edges live in two heaps). Production's index churn is 21
inserted rows per deleted row, so inserts dominate the total.

### Lookup latency (scale 0.25, ms; p50 / p95, mean pages touched)

| Probe | L0 | L1 | L2 | L3 | L4 |
| --- | --- | --- | --- | --- | --- |
| target, 1–3 edges | 0.004 / 0.007, 5 | 0.012 / 0.015, 13 | 0.009 / 0.012, 10 | 0.014 / 0.017, 20 | 0.013 / 0.015, 17 |
| target, 10–1,000 edges | 0.009 / 0.020, 35 | 0.036 / 0.111, 129 | 0.024 / 0.091, 48 | 0.031 / 0.093, 134 | 0.022 / 0.072, 54 |
| 20 most common (LIMIT 100) | 0.017 / 0.022, 83 | 0.058 / 0.084, 311 | 6.7 / 12.1, 55 | 0.022 / 0.066, 77 | 0.024 / 7.4, 24 |
| 568-key batch | 3.4 / 3.5, 11,650 | 13.7 / 15.4, 41,061 | 9.6 / 11.3, 16,707 | 13.2 / 13.4, 32,976 | 9.4 / 10.2, 15,478 |
| source -> all its targets | 0.010 / 0.014, 6.5 | 0.025 / 0.037, 74 | 0.024 / 0.036, 74 | 0.031 / 0.045, 99 | 0.023 / 0.035, 77 |
| **After 3,000 writes, GIN fastupdate on:** target, 1–3 edges | 0.006 / 0.009 | 0.009 / 0.014 | 0.255 / 0.284 | 0.020 / 0.029 | 0.202 / 0.234 |
| same, 568-key batch | 4.2 / 5.0 | 17.5 / 19.5 | 181.8 / 192.7 | 21.3 / 25.9 | 97.5 / 100.1 |
| same, GIN fastupdate off: 1–3 edges / 568-key batch | — | — | 0.016 / 18.0 | — | 0.014 / 15.6 |

The 10,000-key Epic worst case (targets with 1–3 edges, nothing foreign, so every edge is read),
warm median on an idle store: L0 as `delete.rs` writes it 648 ms (sequential scan, 135,787 pages);
L0 probed once per key through `LATERAL` 44 ms (47,940 pages); L1 257 ms; L2 133 ms; **L3 118 ms
(81,222 pages)**; L4 128 ms. After the write workload with GIN fastupdate on: L2 3.3 s, L4 1.5 s
(measured while another benchmark database was loading in the same instance); with fastupdate off:
145 ms and 148 ms.

### Peak memory (scale 0.25)

Every backend's private memory stayed between 3.0 and 16.1 MiB RssAnon (highest: the L4 backfill).
VmHWM (69–301 MiB) is the shared buffers each backend touched, not private memory: lookup sessions
touched L0 69 MiB, L1 140, L2 240, L3 134, L4 242 MiB. The memory pressure that differs is the cached
working set: 15.5 GiB of L0 against 2.2 GiB of L3 for the same edges, with 256 MB shared_buffers.
Backfill of 298,397 sources: L0 314 s and 9,203 MiB WAL; L3 50 s and 1,348 MiB WAL.

## 5. Exactness against the oracle

`server/crates/checklist-difftest/tests/reference_layout.rs` migrates a disposable store to the latest
schema, installs all four prototypes and a second row trigger (`epic_ref_row_proto`) on every table
that has `epic_ref_row`, so the production trigger and the prototypes index the same rows in the
same statements. After every step it compares, for each layout: the complete edge multiset
(`EXCEPT ALL` both ways); the per-source proof rows of `move_verify/epic_references.py`
(`REFERENCE_PROOFS`: count and SHA-256 of hex-sorted targets); both lookup directions for every source;
`epic_unproven_sources`; and the decisions of the five consumers (Epic deletion, purge history
candidates, ticket purge edges, object cleanup, media deletion), for every distinct target in every
project scope and null scope, every dictionary string including orphans, retired targets, one absent
string and each source's whole target set.

Cases: identical IDs in two projects (`e-1`, `t-1`) and in four families (`same-id` as an Epic, a
ticket, a workflow record, a media record and an event); null-scope records and events; project moves
null → A → B → null; a source ID change; keys equal to values; empty keys and values; 512- and
513-byte keys and values; NFC and NFD forms; quotes, backslashes, an emoji; numeric and boolean
values; oversized (2,000,100-byte) record and event documents and an invalid detached payload
(unproven, then repaired); a valid detached payload; a retired target masked in `epic_deleted` and
refused (23503) on write, including an oversized write; deletes; then 300 random records and 150
random events over a hostile vocabulary with three rounds of random updates, project moves and
deletes. While sources are unproven, every layout's Epic deletion reports `unproven`, and the history
and media proofs name the unproven event and record. A negative control removes one L1 edge behind the
trigger and must change the edge set, the digests and at least one decision.

Result (debug test binary `reference_layout-74db947fecdcd7a3`, 2 passed in 157.7 s): 0 differences
at all 20 checkpoints for all four layouts, up to 9,708 edges, 460 sources and 2,743 probes per check;
the negative control showed 1 edge difference, 34 decision differences and different digests. At
benchmark scale, the edge multiset fingerprint (count, XOR and sum of two 64-bit hashes) of every layout
matched the corpus for 7,206,372 edges.

## 6. Recommendation and migration plan

**Adopt L3.** It removes about 14.3 GiB of the 16.75 GiB table, cuts the write cost of a new source
5.7 times in WAL and 5.5 times in dirtied pages, and turns every probe key into an exact unique-index
lookup, which keeps wide Epic proofs at 118 ms instead of a full-table plan. It is plain B-tree: no
hash recheck contract, index-only scans, no GIN pending list.

Trade-offs accepted:

- Single-target lookups take three index descents (dictionary, edges, sources): 3–4 times L0's
  latency and pages, still under 0.3 ms at p99 after writes. A 568-key batch takes 13–26 ms against
  L0's 3–5 ms in the benchmark (for an absent 568-key EXISTS probe the production planner chose a full
  scan, §1).
- Updates write 1.4 times and deletes 2.1 times L0's WAL per source.
- New moving parts: dictionary and shape rows, their concurrent-insert retry (40001), and orphan
  garbage collection.

Not chosen: L4 is 36% smaller than L3 but needs GIN with `fastupdate = off` (with the default pending
list, lookups slowed 10–28× after 3,000 writes) and then writes 2.4 times L3's update WAL. L1 is 1.9
times L3's size for no gain. L2 has L4's costs and is larger. Retaining L0 keeps 60% of the database in
one table and its 27 dirtied pages per new source.

Migration (no step runs against the live store without its own ticket and authorization):

1. **Schema (one short migration).** Create the empty L3 tables and indexes next to
   `epic_incoming_refs`, a backfill watermark table, and `source_kind COLLATE "C"` (which also
   removes the CL-682 collation mismatch for the new index). Empty `CREATE INDEX` keeps it far below
   the CL-697 20 s ceiling.
2. **Dual write.** `index_epic_reference_source` walks the envelope once, splits keys from values
   (`refproto.document_tokens`), and writes both layouts in the same transaction under the same
   shared `epic_reference_fence`; L0 stays authoritative. Measured cost: L0 + L3 per source.
3. **Backfill (online, resumable).** A leased maintenance job walks each structural table and event
   partition in primary-key ranges, `SELECT … FOR SHARE` of up to 500–2,000 rows, computes tokens with
   the same walk and detached-payload checks, and inserts set-based as in the benchmark; it skips
   sources that are already present (the trigger wrote them) and records unproven sources exactly as
   the trigger does. Row share locks stop a concurrent update or delete from landing between the read
   and the write; rows inserted later are covered by step 2. Measured at quarter scale: 298,397
   sources in 50 s with 1,348 MiB WAL; scaled to 1.2 M sources that is about 3.4 minutes of set-based
   writes and 5.3 GiB of WAL, plus the JSON walk (0.055 ms per source, about 1.1 minutes), to be
   spread out (pause on host or WAL-archiver load). L0 cannot seed it: it does not record which
   tokens are keys.
4. **Validation (online, before any read moves).** In REPEATABLE READ chunks by source key, compare
   each source's L0 and L3 proof rows (the oracle of §5); run every consumer predicate against both
   layouts in shadow and log any difference, failing closed to L0's answer. Require zero differences
   over the full table and a soak period.
5. **Cutover.** One deploy switches the five consumers, `move_verify` and the importer
   (`epic_proof_insert_epic_incoming_refs.sql` must classify keys and values) to L3 through a
   `refs_to`-style relation, with keys in a `MATERIALIZED` CTE as today and probed per key. Dual write
   continues, so either code version reads a consistent layout at any snapshot.
6. **Retire L0.** After the soak and a verified backup generation that contains L3, stop writing L0
   and drop it in a later migration (instant; reclaims about 16 GiB, shrinks `pg_dump` and base
   backups accordingly).
7. **Garbage collection.** Orphaned dictionary strings and shapes are harmless to correctness (a probe
   finds the ID and no edges). Remove them in small batches under the exclusive fence, rarely; the
   orphan growth rate is not measured.

Rollback: up to step 6, redeploy the previous consumers (L0 is still maintained) and drop the new
tables. After step 6, rebuild L0 from the source documents with the same backfill tooling; that is why
step 6 waits for a soak and a backup generation.

### 6.1 Phase A as built (CL-769, 19 December 2026)

Steps 1-4 are migrations `070243`-`070247`; readers are unchanged (step 5 onward: CL-782). Changes
from the plan above:

- **Backfill copies L0, not the document.** L0 can hold targets the current document would not
  produce (move-import Epic proofs, rows indexed by older trigger versions), so each source's L3 set
  is its exact L0 set; the re-read document (still `FOR SHARE`) only decides which targets are its
  shape's keys. The rest are values, counted as drift. A last walk copies L0 sources that have no
  structural row (importer raw record IDs).
- **Importer.** `epic_proof_insert_epic_incoming_refs.sql` writes both layouts in one statement.
- **Shapes by key strings.** A shape is found by the SHA-256 of its hex-encoded keys in bytewise
  order and confirmed by its stored key strings, so known shapes never touch the dictionary; the
  dual write also skips L3 when L0's token set is unchanged and edits only the changed values when
  the shape is unchanged. Covering indexes (`targets (target) INCLUDE (id)`, the source key
  `INCLUDE (id, shape)`) make those lookups index-only.
- **Operator control.** `epic_ref_backfill_run` and `epic_ref_validate_run` are procedures that
  commit per batch (200 ms lock timeout, pause ratio, WAL budget, stop flag, resumable);
  `epic_ref_l3_disable` stops L3 writes at once, `epic_ref_l3_rebuild` empties and restarts it, and
  `epic_ref_l3_retire` (the phase A rollback) empties it and leaves it off. A passing validation on
  the current backfill is recorded in `epic_ref_layout.validated_run`.

Rehearsal on a 40 % production-shaped store (480,000 sources, 17.6 M L0 rows; SSD, 48 MiB/s write
cap, production-like settings): migrations 83 ms; backfill 19 min with concurrent writes and 0
conflicts; validation 194 s with 0 differences; L3 **14.0 %** of L0 (71.4 vs 508.9 bytes per edge);
every single-target and single-source lookup under 0.3 ms p99, a 568-key batch 3.1 ms and a
10,000-key set 49 ms. **WAL did not reproduce section 4:** right after a checkpoint the dual write
wrote 333 KB per new source against 170 KB for L0 alone (L3 adds about as much as L0), dominated by
full-page images of random leaves in the dictionary and the reverse edge index; the backfill wrote
about 2.7 GB, including its row locks. Re-measuring steady-state WAL is part of CL-782 before the
reader cutover. Evidence: `/evidence/checklist/2026-12-19-nalgrove-cl-769/`.

### 6.2 Reader cutover and retirement gate as built (CL-782, 19 December 2026)

Steps 5 and 6 of the plan, changed as follows. **Readers switch at run time, not by deploy:**
migration `070255` adds `epic_ref_layout.readers` and two relation functions the planner inlines,
`epic_refs_to(target)` and `epic_refs_from(kind, source, project)`, each with one arm per layout
behind a one-time filter on `epic_ref_reads_l3()`. Every reader (Epic deletion proof,
`clear_object_reason` via `070256`, media deletion edges, retention history candidates, purge edges
and object inventory, automatic clear candidate, cleanup schedule) calls them, so one deploy ships
both paths and `epic_ref_set_readers('l3')` (refused without a completed backfill and a passing
latest validation) or `'l0'` (the rollback) moves every reader at once; a failing validation, a
disable, a rebuild or a retire moves them back to L0. Inside the L3 arm the dictionary probe and the
per-shape source probe are `OFFSET 0` subqueries: a common JSON key fans out to most sources, and
without that fence the estimate made a sequential dictionary scan look cheap under a caller's
`LIMIT 1`. **Step 6 is gated, not yet done:** `070257` adds `epic_ref_retire_l0(soak)`, which records
a receipt only after readers have used L3 for the soak, a validation that started after the move
passed, and a verified backup completed after it; dropping L0 is the follow-up CL-803.

Production-shaped store (HDD scratch, container capped at 4 GB memory and 96 MiB/s writes,
`shared_buffers` 256 MB as production): CL-712 corpus at scale 1.0, 1,197,592 sources, 29.43 M L0
rows (94 % of production), L3 filled through `epic_ref_l3_apply` in the backfill's order, validated
by `epic_ref_validate_run` with 0 differences over 29,476,537 edges (20.7 min on the HDD).

| Measure | Result | Study / earlier |
| --- | --- | --- |
| L3 size | 2.50 GB, **84.9 B per edge**; 20.1 % of this store's freshly built L0 (422 B per edge), about 14.7 % of production's L0 (576 B per edge) | 76.8 B per edge, 14.5 %; projection 2.24-2.42 GiB (+0.4 GB for long strings); this store projects to 2.48 GiB |
| Single target, warm, through `epic_refs_to` (p50 / p99) | rare 0.155 / 0.183 ms; 10-1,000 edges 0.188 / 0.464 ms (L0 0.21 / 0.26-0.28) | under 0.3 ms p99 (rare holds; mid is 1.5 times that) |
| Source -> targets, warm | 0.022 / 0.030 ms (L0 0.027 / 0.044) | 0.031 ms |
| 568-key batch, warm | 4.0 ms (L0 1.9 ms) | 13.2 ms |
| 10,001-key Epic deletion proof, warm | 81-140 ms (L0 37-86 ms), 148,000-179,000 buffer hits | 118 ms |
| same, first run after `shared_buffers` were emptied, OS page cache kept | **110-146 ms** quiet host (124-139 ms with `EXPLAIN ANALYZE`; 99-101 ms was a dropped covering-index trial), 189-248 ms under host load 20-33 (L0 69-146 ms); 21,049 pages read from the OS | budget 250 ms |
| same, disk-cold (container restart, page cache of the data files dropped) | 50-66 s on the HDD (L0 95-102 s); about 21,000 random page reads | CL-768: L0 4.7 s on the SSD |
| Reader statements, warm, L3 / L0 | history candidates (568 keys) 6.0 / 2.9 ms; purge edges (568 keys) 4.3 / 2.9 ms; media deletion edges (50 keys) 0.82 / 0.63 ms; retained-object probe 0.07 / 0.08 ms | |
| Migrations `070254`-`070257` | 17 + 15 + 13 + 14 ms; no table rewrite or index build | 20 s ceiling, 1-2 min fence |
| WAL per new source through `index_epic_reference_source` (full_page_writes on, lz4; after a checkpoint / steady) | L0 alone 55.1 / 12.9 KB; dual write 75.0 / 17.6 KB, so **L3 adds 19.9 / 4.7 KB** | L3 19.6 KB, L0 110.8 KB after a checkpoint (no WAL compression) |
| WAL per update of three values (same) | L0 alone 19.2 / 2.0 KB; dual 36.9 / 4.3 KB, so L3 adds 17.7 / 2.3 KB | L3 7.9 KB, L0 5.5 KB |
| Decision parity at scale (production reader statements, readers on L0 then L3) | 20,201 single-target probes x 4 readers and the 10,000 history events proved alone and against another event: 0 differences | not run in CL-769 |

CL-769's 333 KB against 170 KB per new source included the structural row and its own indexes;
the index-only numbers above match the study for L3, and L0's full-page images are halved by lz4.

A proof of 10,000 history events touches about 21,000 random pages in either layout (dictionary,
edge index and source row per key in L3; target index and heap in L0), so no index layout meets
250 ms from disk; L3 halves the disk-cold time and keeps the budget whenever its 2.5 GB working set
is in the page cache, which production's 16 GB container limit holds and its 18 GB L0 does not. A
first proof that still spends the budget refuses as `reference_budget_exceeded` and is repeated
(CL-702). L3 is slower than L0 when everything is cached (about 18 against 5 buffer touches per key).
Evidence: `/evidence/checklist/2026-12-19-nalgrove-cl-782/`.

### 6.3 L0 retirement, online rollback rebuild and orphan GC as built (CL-803, 20 December 2026)

Step 6 of the plan (phase C) is implemented in migrations `070258`-`070261`:

- **Receipt and precondition gate (`070258`).** On any populated store (`projects`,
  `epic_incoming_refs`, `epic_ref_layout`, or `epic_ref_sources` non-empty), `070258` refuses
  with `SQLSTATE '55000'` unless `epic_ref_retirement_receipts` has a row with well-formed
  `evidence` and `epic_ref_l0_retirement_check(soak)` passes (readers on `'l3'` for at least
  `soak` >= 1 day, latest finished validation passing after `readers_since`, and a verified
  complete backup generation finished after that validation). Brand-new empty stores proceed
  directly to L3-only while leaving `epic_ref_layout` empty (preserving `move_verify`
  `empty_relations`).
- **L3-only write path and `val_digest` skip (`070258`, `070261`).** All writes to
  `epic_incoming_refs` stop across `index_epic_reference_source`, `epic_ref_forget_events`, and
  the importer statement (`epic_proof_insert_epic_incoming_refs.sql`, which now calls
  `epic_ref_l3_add_values` only). `070258` adds metadata-only `epic_ref_sources.val_digest bytea`
  (no table rewrite or index build inside the deploy fence) storing the SHA-256 of sorted
  hex-encoded value-only tokens (`'\x'` when value-less) so unchanged re-indexes return
  immediately without touching `epic_ref_edges`; `epic_ref_l3_add_values` clears `val_digest` on
  existing sources so added proofs are never treated as unchanged. `epic_ref_target_ids` uses a
  single-CTE `JOIN unnest(tokens)` probe (pure `Index Only Scan` on `epic_ref_targets_target_key`
  at production scale).
- **L3-only read path and instant drop (`070258`).** `epic_refs_to` and `epic_refs_from` are
  replaced with pure inlined L3-only SQL (no `epic_incoming_refs` arm; `epic_ref_reads_l3()`
  returns `true` whenever `epic_incoming_refs` is absent), with both `epic_ref_sources` lookups
  in `epic_refs_to` fenced via `CROSS JOIN LATERAL (... OFFSET 0)` so project/kind filters always
  probe `epic_ref_sources_pkey` / `epic_ref_sources_shape_idx` (eliminating `history_candidates`
  `f03e5ff02f09` `index_filter_heavy` under real production L3 statistics from CL-802). `070258`
  then executes `DROP TABLE checklist.epic_incoming_refs;` (instant inside the deploy fence).
- **Workload budgets restored.** Pre-L3 `budget_table.rs` ceilings are restored (`<= 3,491` for
  `claim_work_productive` and `<= 3,412` for `backup_incremental_capture`). Across 5 consecutive
  disposable PG 19 runs: `backup_incremental_capture` measured **2,597-2,624** buffers (below
  pre-L3 `2,668-2,678` and down ~1,000 from CL-769 dual write `3,611-3,620`), warm steady-state
  `claim_work_lock_wait` measured **1,054-1,060** buffers (**-36 %** vs pre-L3 `1,650-1,662`),
  and cold-backend first-write `claim_work_productive` (which also creates two shapes absent from
  the seeded corpus) dropped from `4,143-4,166` to **2,971-2,985** (506-520 buffers below the
  restored `3,491` ceiling).
- **Online L0 rollback rebuild (`070259`-`070261`).** All L0-referencing helpers and parity
  validators use dynamic SQL so no catalog function breaks after `DROP TABLE`, and
  `epic_ref_l3_disable`/`epic_ref_l3_rebuild`/`epic_ref_l3_retire`/`epic_ref_backfill_prepare`/
  `epic_ref_set_readers('l0')` refuse with `55000` while L0 is retired. To roll back to L0 after
  Phase C, an operator runs `epic_ref_l0_rebuild_prepare()` (recreates `epic_incoming_refs`, its
  unique constraint, `epic_incoming_target_idx`, mirrored grants from `epic_ref_sources`, and
  live dual writers), `CALL checklist.epic_ref_l0_rebuild_run(...)` (short batched copy under
  `epic_reference_fence` with `200ms` `lock_timeout`, `pause_ratio`, and `max_wal_mb_per_s`),
  `CALL checklist.epic_ref_validate_run(...)` (0 differences required), and
  `epic_ref_set_readers('l0')` (installs dual-arm readers and switches to `'l0'`).
- **Orphan dictionary and shape GC (`070261`).** `epic_ref_gc_orphans_step(batch)` and resumable
  `CALL checklist.epic_ref_gc_orphans_run(batch, pause_ratio, max_seconds)` reclaim unreferenced
  `epic_ref_shapes` (and `epic_ref_shape_keys`) followed by unreferenced `epic_ref_targets` in
  bounded batches under exclusive `epic_reference_fence FOR UPDATE` with `200ms` `lock_timeout`
  and lock-conflict retries (revoked from `PUBLIC`).
- **Production L3 stats (`production-stats.json`, `sql_plans`).** Real production L3 stats from
  CL-802 (`1,212,397` sources, `13,061,061` value edges, `1,795,410` targets, `1,749` shapes,
  `81,920` shape keys; `/evidence/checklist/2026-12-20-nalgrove-cl-802/l3-stats-prod.txt`) are
  merged into `server/sql/production-stats.json` (and `epic_incoming_refs` removed), with the 6
  estimate-driven `epic_refs_to` shape-key fan-out findings allowlisted in `plan-allowlist.toml`.

**CL-803 Phase C production-shaped rehearsal (20 December 2026, capped disposable PostgreSQL 19 on
HDD `/mnt/pool/scratch/checklist-tests/cl803/prod-pg`: 4 CPUs, 4 GiB RAM, 0 swap,
`io.max` 48 MiB/s `/dev/md0` and 96 MiB/s `/dev/md127`, `shared_buffers=256MB`,
`wal_compression=lz4`, `random_page_cost=4`, `jit=off`, `1,197,593` sources / `29.48 M` L0 edges /
`9.99 M` L3 value edges / `3.07 M` targets; full logs in
`/evidence/checklist/2026-12-20-nalgrove-cl-803/`):**

| Rehearsal check | Result |
| --- | --- |
| `070258` gate refusals (no receipt; receipt with soak < 7d; receipt without verified post-validation backup) | All 3 refused with `SQLSTATE 55000`; `epic_incoming_refs` untouched |
| Passing deploy-fence migrations (`070258`-`070261`) | `480.6 + 98.3 + 91.7 + 100.8 = 771.3 ms` (< 0.8 s inside 1-2 min fence) |
| Instant `DROP TABLE epic_incoming_refs` reclaimed space | `12,432,121,856 B` (`11.58 GiB`: `4.20 GiB` heap + `7.38 GiB` indexes); DB `16.91 -> 5.33 GiB` (`-68.5 %`); L3 unchanged at `2.26 GiB` |
| Warm post-drop L3-only `EXPLAIN (ANALYZE, BUFFERS)` | `delete_proof` (10,001 keys) `126.3 ms`; `history_candidates` (568 keys) `8.62 ms`; `purge_edges` (568 keys) `4.88 ms`; `deletion_edges` (50 keys) `1.00 ms`; `retained_probe` (2 keys) `0.051 ms` |
| `val_digest` skip & `add_values` invalidation | Unchanged re-index: `0` edge inserts / `0` deletes; `add_values` cleared digest (`true`), subsequent re-index restored digest (`true`) |
| Orphan GC at 1.2 M-source / 3.07 M-target scale (501 orphan shapes, 1,005 orphan targets) | `epic_ref_gc_orphans_step(100)`: `3.11 ms` (100 shapes); `epic_ref_gc_orphans_run(2000, 0.0)`: `24.17 s` (401 shapes, 1,005 targets, 384 batches, 0 conflicts); `0` orphans left, all `1,197,593` live sources untouched |
| Online L0 rollback rebuild (1.2 M store, resumable throttled) | `set_readers('l0')` refused `55000` before prepare and before completion; `prepare()` `46.5 ms`; two 45 s slices (`pause_ratio=0.5`, `max_wal_mb_per_s=32`): `52` batches, `0` conflicts, `104,000` sources (`2.35 M` L0 edges); concurrent dual-write wrote `2` L0 / `2` L3 rows |
| Full 100 % online L0 rollback (`25,008` corpus sources, `771,021` L0 edges) | `prepare()` `12.9 ms`; `rebuild_run` `21.5 s` (13 batches, 0 conflicts); `validate_run` `10.5 s` (`0` differences); `set_readers('l0')` succeeded; 200-target L3-only vs rebuilt-L0 `epic_refs_to`: `0` differences |

## 7. Not measured

Concurrency (contention on hot dictionary rows and on the edge-index leaves of hot targets, the 40001
retry rate; CL-782 saw cross-statement dictionary deadlocks only in a loader that wrote 2,000 sources per
transaction from four sessions, which commands retry as 40P01), long-horizon production orphan growth
rate (online orphan GC is now implemented and tested in CL-803), `int4` IDs (would shrink edge rows
further), partitioning by kind or by event month, and the real backfill walk over production documents
with detached payloads.

## 8. Reproduce

Harness: `/evidence/checklist/2026-12-19-nalgrove-cl-712/bench/` (sha256 in the CL-712 report);
production aggregates: `…/prod-stats/`; results JSON: `…/bench/results/`.

```sh
# Oracle (host; disposable PostgreSQL 19; never DATABASE_URL)
cd server && cargo test --locked -p checklist-difftest --test reference_layout --no-run
CHECKLIST_TEST_DATABASE_URL=postgresql://postgres:<pw>@127.0.0.1:<port>/postgres \
  target/debug/deps/reference_layout-<hash> --test-threads 2 --nocapture
# Benchmark (host; CL712_PG_PASSWORD set; bench container on 127.0.0.1:55439)
cd /srv/ai/evidence/checklist/2026-12-19-nalgrove-cl-712/bench
./run_scale.sh bench_s0625 0.0625 && ./run_scale.sh bench_s25 0.25 && ./run_gin_off.sh bench_s25g 0.25
python3 -I epic_probe.py bench_s25 vacuumed-quiet
python3 -I validate_corpus.py bench_s25 4.5
python3 -I report.py bench_s0625 bench_s25 bench_s25g
```
