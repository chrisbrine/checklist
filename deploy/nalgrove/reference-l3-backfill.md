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
- Each of these commands also sends readers back to L0 (section 5), so stopping or retiring L3
  changes no answer. When readers currently use L3, run `SELECT checklist.epic_ref_set_readers('l0');`
  first before calling `epic_ref_l3_rebuild()` or `epic_ref_l3_retire()` so `TRUNCATE` does not
  contend with in-flight `REPEATABLE READ` readers. Dropping the empty tables needs a later forward
  migration.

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
- Readers go back to L0 by themselves when a validation run fails, and on
  `epic_ref_l3_disable()`, `epic_ref_l3_rebuild()` and `epic_ref_l3_retire()`.
- Keep validating while readers use L3 (for example weekly, and before phase C).

## 6. Retiring `epic_incoming_refs` (phase C)

```sql
SELECT checklist.epic_ref_l0_retirement_check();  -- the recorded parity, or why not yet
SELECT checklist.epic_ref_retire_l0();             -- record the receipt (default soak 7 days)
```

The gate refuses (55000) and names what is missing unless readers have used L3 for the whole
soak (at least one day), the latest finished validation passed on the current backfill and
started after readers moved, and a verified complete backup generation finished after that
validation. The receipt only records that parity; L0 is still written and `l0` is still the
rollback. Stopping L0 writes and dropping `epic_incoming_refs` and its indexes is a later
migration that refuses without a receipt (CL-803, with its own deploy authorization). After that
drop, rollback means rebuilding L0 from L3 before readers return to `l0`.

## Rehearsal (production-shaped disposable PostgreSQL 19, 19 December 2026)

Store: 480,000 sources and 17.6 M L0 rows (56 % of production's edges), SSD, container capped at
48 MiB/s writes, production-like settings. Migrations 070243-070247 took 83 ms. The backfill at
the defaults above took 19 min with concurrent writes (0 conflicts) and wrote about 2.7 GB of WAL
on its own, including the `FOR SHARE` row locks on every source row and full-page images after
checkpoints; expect about 50 minutes and 7 GB of WAL for production's 1.2 M sources, and raise
`pause_ratio` if the host is busy. Validation took 194 s with 0 differences. L3 was 14.0 % of L0's
size (71 vs 509 bytes per edge). `epic_ref_l3_disable()` took 11 ms and `epic_ref_l3_rebuild()`
247 ms. Details, caps and all timings: `/evidence/checklist/2026-12-19-nalgrove-cl-769/`.
