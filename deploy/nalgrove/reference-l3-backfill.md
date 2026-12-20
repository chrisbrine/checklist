# Compact reference layout: backfill and validation (CL-769)

Migrations `070243`-`070247` add the compact L3 reference layout next to
`checklist.epic_incoming_refs` (L0) and dual write both from the same trigger call
(design: [reference-index-layout-study.md](../../docs/server/reference-index-layout-study.md),
section 6). Readers use L0 until an operator moves them with the validated reader switch
(section 5, migrations `070255`-`070256`, CL-782). Sources written before the deploy reach L3
only through the backfill below.

Run every command as the migration role with `psql -X -v ON_ERROR_STOP=1`, outside an
explicit transaction block (the procedures commit after every batch). Only an operator runs
them; the server never starts a backfill or a validation.

## 1. State

```sql
SELECT * FROM checklist.epic_ref_layout;
SELECT source_table, done, rows_read, drift_sources, carried_edges, updated_at
FROM checklist.epic_ref_backfill ORDER BY ordinal;
```

Both tables stay empty until the first operator command: no `epic_ref_layout` row means L3 is
maintained (`l3_writes` defaults to true). The backfill creates the row and its walks when it
first runs. Each row of `epic_ref_backfill` is one walk, in order: every table with the
`epic_ref_row` trigger in primary-key order, then `epic_incoming_refs` itself for the sources
that no structural row produces (move-import Epic proofs stored under raw record IDs).

## 2. Backfill (online, resumable, throttled)

```sql
CALL checklist.epic_ref_backfill_run(batch => 200, pause_ratio => 1.0,
                                     max_wal_mb_per_s => 8, max_seconds => 3600);
```

- Each batch is one short transaction: it holds the shared `epic_reference_fence` (like every
  reference writer), locks its source rows `FOR SHARE` so no update or delete lands between
  the read and the write, and gives up a lock after 200 ms (`lock_timeout`), so production
  writers wait at most that long for the backfill and never the other way round. A batch that
  meets a lock, deadlock or serialization conflict is counted and retried in the next pass.
- For every source the backfill copies its exact L0 edge set into L3 and re-reads the row
  only to learn which of those targets are the document's keys (its shape). Targets the
  current document would not produce stay as values; `drift_sources` and `carried_edges`
  count them. Sources already written by the dual-write trigger are rewritten to the same set.
- After each batch the procedure sleeps `pause_ratio` times the batch's duration, and longer
  when the batch wrote WAL faster than `max_wal_mb_per_s`.
- Stop it from another session with `UPDATE checklist.epic_ref_layout SET backfill_stop = true;`
  (it stops after the current batch) or let `max_seconds` pass; `CALL` again to resume from
  the recorded position. When every walk is done it records `backfill_completed_at`.

## 3. Validation

```sql
CALL checklist.epic_ref_validate_run(batch => 500, pause_ratio => 1.0);
SELECT * FROM checklist.epic_ref_validation_runs ORDER BY id DESC LIMIT 1;
SELECT kind, count(*) FROM checklist.epic_ref_validation_diffs WHERE run = <id> GROUP BY kind;
```

A run compares every L0 source's edge count and SHA-256 of its hex-sorted targets (the
`move_verify` REFERENCE_PROOFS form) with L3's, both read in one statement snapshot, then
checks every L3 source for a source missing from L0 and for dangling edge, target and shape
rows. It refuses to start before a completed backfill and is resumable like the backfill. A
run with zero differences against the current backfill is recorded in
`epic_ref_layout.validated_run`; the reader cutover (next phase) requires it.

## 4. Stop or roll back

- `SELECT checklist.epic_ref_l3_disable();` stops all L3 maintenance at once, without a
  deploy, for example if L3 writes fail. Production keeps maintaining L0 only; L3 is stale
  and its backfill and validation records are cleared.
- `SET lock_timeout = '5s'; SELECT checklist.epic_ref_l3_rebuild();` empties L3 under the
  exclusive corpus fence (it waits for in-flight reference writers), restarts its identities
  and turns maintenance back on; run the backfill and the validation again afterwards. Stop a
  running backfill first (`backfill_stop`, then wait for its `CALL` to return): since `070254`
  a run that finds L3 rebuilt, retired or disabled under it stops without marking anything
  complete, but a new `CALL` should start only after the old one has exited.
- Phase A rollback: `SET lock_timeout = '5s'; SELECT checklist.epic_ref_l3_retire();` stops L3
  maintenance and empties L3 under the same fence; `epic_incoming_refs` is untouched and writes
  keep working. `epic_ref_l3_rebuild()` and a new backfill undo it.
- Before phase C retirement, each of these commands also sends readers back to L0 (section 5),
  so stopping or retiring L3 changes no answer. After phase C (`070258`-`070261`),
  `epic_ref_l3_disable()`, `epic_ref_l3_rebuild()`, `epic_ref_l3_retire()`, and
  `epic_ref_l3_reset(...)` refuse (`55000`) until L0 has been rebuilt, validated, and switched
  with `SELECT checklist.epic_ref_set_readers('l0');` first (section 6.2), which installs the
  dual-arm L0/L3 readers before L3 can be disabled or truncated. When readers currently use L3,
  always run `SELECT checklist.epic_ref_set_readers('l0');` first before calling
  `epic_ref_l3_rebuild()` or `epic_ref_l3_retire()` so `TRUNCATE` does not contend with in-flight
  `REPEATABLE READ` readers. Dropping the empty tables needs a later forward migration.

## 5. Reader cutover (phase B) and its rollback

```sql
SELECT checklist.epic_ref_set_readers('l3');   -- move every reader to L3
SELECT checklist.epic_ref_reads_l3();          -- true while readers use L3
SELECT readers, readers_since, validated_run FROM checklist.epic_ref_layout;
SELECT checklist.epic_ref_set_readers('l0');   -- rollback: instant, no deploy
```

- The switch to `l3` refuses (55000) unless L3 is maintained, the backfill completed and the
  latest finished validation run found no difference on that backfill. Run section 3 first.
- Every reader statement checks the switch once per statement, and dual write keeps both
  layouts equal, so a switch while the service runs changes no answer and needs no restart.
- Before phase C retirement, readers go back to L0 by themselves when a validation run fails,
  and on `epic_ref_l3_disable()`, `epic_ref_l3_rebuild()` and `epic_ref_l3_retire()`. After
  phase C (`070258`-`070261`), switch readers explicitly with `epic_ref_set_readers('l0')` after
  rebuilding and validating L0 (section 6.2) before disabling or resetting L3.
- Keep validating while readers use L3 (for example weekly, and before phase C).

## 6. Retiring `epic_incoming_refs` (phase C, CL-803)

### 6.1 Pre-deploy gate and retirement migration (`070258`-`070261`)

Before deploying `070258`-`070261` to a populated store, record the parity receipt on the live
`070257` schema:

```sql
SELECT checklist.epic_ref_l0_retirement_check();  -- the recorded parity, or why not yet
SELECT checklist.epic_ref_retire_l0();             -- record the receipt (default soak 7 days)
```

The gate refuses (`55000`) and names what is missing unless readers have used L3 for the whole
soak (at least one day), the latest finished validation passed on the current backfill and
started after readers moved, and a verified complete backup generation finished after that
validation.

During deploy, `070258_retire_epic_incoming_refs.sql` re-verifies that receipt and
`epic_ref_l0_retirement_check(soak)` on any populated store (`projects`, `epic_incoming_refs`,
`epic_ref_layout`, or `epic_ref_sources` non-empty) and refuses with `55000` if either is
missing or invalid. On a brand-new empty store it proceeds cleanly while leaving
`epic_ref_layout` empty. When the gate passes, `070258`-`070261`:

- add metadata-only `epic_ref_sources.val_digest bytea` (no table rewrite or index build) so
  unchanged re-indexes return immediately without touching `epic_ref_edges`;
  `epic_ref_l3_add_values` clears `val_digest` whenever it appends values to an existing source;
- stop all L0 writes across `index_epic_reference_source`, `epic_ref_forget_events`, and the
  move-import Epic proof statement (`epic_proof_insert_epic_incoming_refs.sql`);
- install pure inlined L3-only `epic_refs_to` and `epic_refs_from` (with `epic_ref_reads_l3()`
  returning `true`) and execute an instant `DROP TABLE checklist.epic_incoming_refs;`;
- refuse `epic_ref_l3_disable()`, `epic_ref_l3_rebuild()`, `epic_ref_l3_retire()`,
  `epic_ref_backfill_prepare()`, and `epic_ref_set_readers('l0')` (`55000`) while L0 is retired.

Before deploying `070258`-`070261` on Nalgrove, update Fleet's post-migration grant script to match
`deploy/nalgrove/README.md` (remove `checklist.epic_incoming_refs` from the `recovery` role
`GRANT INSERT, DELETE` statement so post-migration grants do not fail on the dropped table).

### 6.2 Online L0 rollback rebuild from L3

If an operator ever needs to return readers to L0 after `070258` dropped `epic_incoming_refs`,
rebuild L0 online from L3 before flipping readers:

```sql
SELECT checklist.epic_ref_l0_rebuild_prepare();    -- recreates epic_incoming_refs + indexes + dual writers
CALL checklist.epic_ref_l0_rebuild_run(batch => 500, pause_ratio => 1.0,
                                       max_wal_mb_per_s => 8, max_seconds => 3600);
CALL checklist.epic_ref_validate_run(batch => 500, pause_ratio => 1.0);
SELECT checklist.epic_ref_set_readers('l0');       -- installs dual-arm readers and switches to l0
```

- `epic_ref_set_readers('l0')` refuses (`55000`) until `epic_incoming_refs` exists,
  `epic_ref_l0_rebuild_run` has finished (`l0_rebuild_completed_at` recorded), and the latest
  validation run passed with zero differences against that completed rebuild. It is also the
  required prerequisite before calling `epic_ref_l3_disable()`, `epic_ref_l3_rebuild()`,
  `epic_ref_l3_retire()`, or `epic_ref_l3_reset(...)` (which all refuse with `55000` while
  `readers <> 'l0'` so pure L3-only readers are never left pointing at a frozen or empty L3).
- `epic_ref_l0_rebuild_run` copies every L3 source (its shape's keys plus its value edges) in
  short batches under the exclusive `epic_reference_fence` (`FOR UPDATE`) with
  `lock_timeout = '200ms'`, `pause_ratio`, and `max_wal_mb_per_s` throttling while live dual
  writes keep new mutations in sync. Stop it cleanly via
  `UPDATE checklist.epic_ref_layout SET l0_rebuild_stop = true;` and resume by calling it again.

### 6.3 Orphan dictionary and shape garbage collection

Because L3 retains dictionary tokens (`epic_ref_targets`) and key shapes (`epic_ref_shapes` /
`epic_ref_shape_keys`) when sources are edited or deleted, operators can reclaim unreferenced
rows online in small batches:

```sql
CALL checklist.epic_ref_gc_orphans_run(batch => 200, pause_ratio => 1.0, max_seconds => 600);
```

Each batch takes the exclusive `epic_reference_fence FOR UPDATE` with `lock_timeout = '200ms'`
(retrying on lock conflict so live writers are never stalled), deletes up to `batch` unreferenced
shapes (and their `epic_ref_shape_keys`) first, and then deletes up to `batch` unreferenced
`epic_ref_targets` referenced by neither `epic_ref_edges` nor `epic_ref_shape_keys`. Both
`epic_ref_l0_rebuild_*` and `epic_ref_gc_orphans_*` routines are revoked from `PUBLIC`.

## Rehearsal (production-shaped disposable PostgreSQL 19, 19 December 2026)

Store: 480,000 sources and 17.6 M L0 rows (56 % of production's edges), SSD, container capped at
48 MiB/s writes, production-like settings. Migrations 070243-070247 took 83 ms. The backfill at
the defaults above took 19 min with concurrent writes (0 conflicts) and wrote about 2.7 GB of WAL
on its own, including the `FOR SHARE` row locks on every source row and full-page images after
checkpoints; expect about 50 minutes and 7 GB of WAL for production's 1.2 M sources, and raise
`pause_ratio` if the host is busy. Validation took 194 s with 0 differences. L3 was 14.0 % of L0's
size (71 vs 509 bytes per edge). `epic_ref_l3_disable()` took 11 ms and `epic_ref_l3_rebuild()`
247 ms. Details, caps and all timings: `/evidence/checklist/2026-12-19-nalgrove-cl-769/`.

## Phase C rehearsal (production-shaped disposable PostgreSQL 19, 20 December 2026)

Store: full scale 1.0 corpus (`1,197,593` sources, `29.48 M` L0 rows, `9.99 M` L3 value edges,
`3.07 M` targets), HDD, container capped via `disposable_caps.py` (`4` CPUs, `4 GiB` RAM, `0` swap,
`io.max` `48 MiB/s` `/dev/md0` and `96 MiB/s` `/dev/md127`), production-like settings
(`shared_buffers=256MB`, `wal_compression=lz4`, `random_page_cost=4`, `jit=off`). All three
`070258` negative checks (missing receipt, soak < 7 d, missing verified post-validation backup)
refused with `SQLSTATE 55000` leaving `epic_incoming_refs` intact. With a valid receipt and passing
check, migrations `070258`-`070261` ran in `771.3 ms` total (`480.6 + 98.3 + 91.7 + 100.8 ms`) and
instant `DROP TABLE epic_incoming_refs` reclaimed `11.58 GiB` (`16.91 -> 5.33 GiB`, `-68.5 %`),
leaving L3 untouched at `2.26 GiB`. Post-drop warm L3-only queries ran in `126.3 ms` (10,001-key
`delete_proof`), `8.62 ms` (568-key `history_candidates`), `4.88 ms` (`purge_edges`), `1.00 ms`
(50-key `deletion_edges`), and `0.051 ms` (2-key `retained_probe`); `val_digest` skipped unchanged
re-indexes with `0` edge writes and invalidated cleanly on `epic_ref_l3_add_values`. Orphan GC
removed `501` orphan shapes and `1,005` orphan targets across the 3.07 M-target table in `24.17 s`
(`384` batches, `0` lock conflicts; `3.11 ms` for a 100-shape step) with `0` live sources touched.
Online L0 rollback refused `set_readers('l0')` (`55000`) before prepare and before rebuild
completion, prepared in `46.5 ms` on the 1.2 M store, resumed across two throttled 45 s slices
(`104,000` sources / `2.35 M` L0 edges, `0` conflicts) with live concurrent dual-writes, and
completed 100 % end-to-end on a 25,008-source corpus subset (`prepare` `12.9 ms`, `rebuild_run`
`21.5 s`, `validate_run` `10.5 s` with `0` differences, `set_readers('l0')`, and `0` differences
across 200 targets). Full logs and caps: `/evidence/checklist/2026-12-20-nalgrove-cl-803/`.
