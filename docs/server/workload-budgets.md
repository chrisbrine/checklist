# Runtime Workload and Memory Budgets

`checklist-difftest/tests/workload_budgets.rs` adds runtime cost checks alongside the static [SQL plan guard](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691) (`sql_plans`) and end-to-end [workflow timing](workflow-effort-comparison.md) (`workflow_effort_compare`).

Query-plan shape checks catch sequential scans, external sorts, and unindexed filters, but a valid `Index Scan` plan can still regress production through N+1 round trips, wide result payloads, empty queue polling, long transactions, or heap bloat. Runtime workload budgets measure those costs directly on disposable PostgreSQL 19 fixtures and bind every observation window to a build identity and counter-reset boundaries.

## Release Attribution and Reset Boundaries

On 18 December 2026, production `pg_stat_statements` still showed the superseded backup preseal query (`queryid = 7421542751093763443`, `calls = 9,138`, `temp_blks_written = 76,645,572`) at rank 1 even after the 17 December 19:00 UTC bounded-preseal deploy stopped running it, because `pg_stat_statements_info.stats_reset` was `2026-12-17 04:48:24 UTC` and `pg_stat_database.stats_reset` was `NULL` (`temp_files = 276,445`, `temp_bytes = 1,034,339,274,977`).

To prevent historical work from being misattributed to a current release:

- **Build identity:** Every report records `service_version`, `build_commit`, `build_profile`, `transfer_edge_sha256` (or explicit `not_bundled_in_dev_build`), `postgres_version`, and `latest_migration` (`public._sqlx_migrations`). The server runtime (`diagnostics_summary.service.build_id`) now reports `CHECKLIST_BUILD_COMMIT` when set at build time (falling back to `"development"`).
- **Bounded observation windows:** Cost attribution computes deltas between a `start` and `end` snapshot (`attribute_window`).
- **Hard invalidation on boundaries:** Any window whose start/end snapshots differ in `build_commit`, `service_version`, `postgres_version`, `latest_migration`, `deploy_started_at`, `db_stats_reset`, `pg_stat_statements_reset`, `pg_stat_statements_dealloc`, or show counter regression returns `invalidated` (`release_boundary_crossed`, `counter_reset_detected`, `statement_eviction_detected`, or `counter_regression_detected`) with `db_delta = null` instead of fabricating a delta.

## Separated Memory Model

Memory reports keep three distinct layers separate so page cache and allocator retention cannot be confused with application heap growth:

1. **Process RSS** (`/proc/self/status` + `/proc/self/smaps_rollup`): `rss_bytes`, `peak_rss_bytes` (`VmHWM`), `rss_anon_bytes`, `rss_file_bytes`, `rss_shmem_bytes`, `pss_bytes`, `pss_anon_bytes`, `pss_file_bytes`, and `private_dirty_bytes`.
2. **Allocator usage** (`CountingAllocator` wrapping `tikv-jemallocator` on Linux): `current_allocated_bytes`, `window_peak_allocated_bytes`, `process_peak_allocated_bytes`, `window_allocated_total_bytes`, allocation/deallocation op counts, plus optional jemalloc arena stats (`_rjem_mallctl`: `allocated`, `active`, `resident`, `mapped`, `retained`). When the binary is compiled without jemalloc's `stats` feature, `jemalloc` is `null` and `unavailable_metrics` records `allocator_jemalloc_stats: jemalloc_stats_disabled`.
3. **Container / cgroup v2 file cache** (`/proc/self/cgroup` -> `/sys/fs/cgroup/<rel>/memory.stat`, `memory.current`, `memory.peak`): `file_bytes`, `active_file_bytes`, `inactive_file_bytes`, `file_mapped_bytes`, `file_dirty_bytes`, `anon_bytes`, `slab_bytes`, and `kernel_bytes`, tagged with a bounded scope enum (`container_root` or `cgroup_v2_leaf`, never raw cgroup paths).

Any missing source (for example `pg_stat_statements` on a disposable instance without `shared_preload_libraries = 'pg_stat_statements'`, or `buffer_reads_per_useful_result` when `useful_results == 0`) is listed explicitly under `unavailable_metrics` with a stable reason string.

## Privacy and Bounded Labels

Reports never contain ticket titles/briefs/notes, secrets, tokens, private keys, host/workspace paths, raw SQL bind arguments, or unbounded project/ticket/session IDs. The harness seeds both a ticket-content canary (`SYNTH_TICKET_CONTENT_CANARY_CL717`) and a raw-argument search canary (`SYNTH_RAW_ARGUMENT_CANARY_CL717`), asserts neither appears anywhere in serialized JSON output, and enforces closed allowlists for `category` (6 classes) and `workflow` (13 IDs).

## Disposable Corpus and Calibrated Budgets

Fixture corpus `wl_disposable_120t_180m_154j_12o`: 2 projects, 120 tickets (60 queued, 20 active, 40 closed >300 days), 180 messages, 60 events, 12 managed S3 objects (in-process stub + local age-encrypted backup root), 154 completed `storage_jobs`, and 4 queued `worker_jobs`. Seeding runs on a dedicated connection that closes after `VACUUM ANALYZE` so seeding and autovacuum buffer hits do not leak into measurement windows.

The table below shows 3-run measured values on disposable PostgreSQL 19.0 (`nalgrove`, Pass 38 integrated working tree at migration `70235`, debug build) alongside the enforced ceilings in `tests/workload_budgets/budget_table.rs`. Pass 38 sibling work in retention (CL-713), background queues (CL-714), compact lists (CL-715), and change feeds (CL-716) lowers costs under these ceilings.

| Workflow | Category | Measured Queries | Budget Queries | Measured PG Bytes | Budget PG Bytes | Measured Buf Reads | Budget Buf Reads | Measured Buf/Useful | Measured Temp B | Measured Peak Alloc | Budget Peak Alloc | Sibling Sensitivity |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `read_ticket_page_compact` | `reads` | 10 | <= 30 | 17,453 | <= 120,000 | 129 | <= 4,000 | 2.6 | 0 | 0.8 MiB | <= 16 MiB | CL-715 lowers bytes/buffers |
| `read_task_context` | `reads` | 23 | <= 32 | 5,751-5,752 | <= 25,000 | 1,139-1,163 | <= 2,500 | 1,139-1,163 | 0 | 0.8 MiB | <= 16 MiB | - |
| `read_browser_rich_tickets` | `reads` | 14 | <= 30 | 28,225-28,226 | <= 100,000 | 223 | <= 2,500 | 8.9 | 0 | 1.1 MiB | <= 16 MiB | CL-715 may lower |
| `claim_work_productive` | `claims` | 70 | <= 90 | 6,575-6,578 | <= 25,000 | 2,743-2,748 | <= 4,500 | 2,743-2,748 | 0 | 0.9 MiB | <= 16 MiB | - |
| `claim_work_contended` | `claims` | 49 | <= 65 | 4,944 | <= 20,000 | 320-321 | <= 1,500 | n/a (empty=1) | 0 | 0.9 MiB | <= 16 MiB | - |
| `claim_work_lock_wait` | `claims` | 70 | <= 90 | 6,578 | <= 25,000 | 1,653-1,654 | <= 12,000 | 1,653-1,654 | 0 | 0.9 MiB | <= 16 MiB | Lock probe (45-52 ms) |
| `change_feed_initial` | `change_feeds` | 18 | <= 40 | 2,931-2,932 | <= 100,000 | 438-440 | <= 4,000 | 219-220 | 0 | 0.9 MiB | <= 16 MiB | CL-716 lowers queries/bytes |
| `change_feed_steady_empty` | `change_feeds` | 15 | <= 30 | 1,519 | <= 25,000 | 95 | <= 1,500 | n/a | 0 | 0.9 MiB | <= 16 MiB | CL-716 lowers queries/bytes |
| `retention_scan_turn` | `retention` | 17 | <= 120 | 409 | <= 200,000 | 1,125 | <= 20,000 | 1,125 | 0 | 0.9 MiB | <= 16 MiB | CL-713/CL-714 lower work |
| `queue_claim_productive` | `background_queues` | 24 | <= 36 | 1,040 | <= 16,000 | 150 | <= 1,000 | 37.5 | 0 | 0.9 MiB | <= 16 MiB | CL-714 lowers wakeups |
| `queue_claim_empty_poll` | `background_queues` | 20 | <= 30 | 460 | <= 12,000 | 368 | <= 1,200 | n/a (empty=5) | 0 | 0.9 MiB | <= 16 MiB | CL-714 reduces empty polls |
| `backup_preseal_batch` | `backups` | 24 | <= 36 | 1,970 | <= 20,000 | 1,061-1,062 | <= 6,000 | 106.1-106.2 | 0 | 2.2-2.6 MiB | <= 16 MiB | - |
| `backup_incremental_capture` | `backups` | 175 | <= 220 | 14,617 | <= 60,000 | 2,706-2,723 | <= 12,000 | 2,706-2,723 | 0 | 1.4-1.5 MiB | <= 16 MiB | - |

All 13 workflows enforce `temp_bytes <= 0`, bounded `tx_max_ms` (`500 ms` reads/claims/feeds/queues, `1,000-2,000 ms` lock-wait/retention/backups), `lock_wait_ms <= 0` except the intentional `claim_work_lock_wait` probe (`<= 1,000 ms`), and `empty_claims` matching the scenario (`1` for contended claim, `5` for the 5-poll empty queue probe, `0` elsewhere).

## Negative Proofs and Monitoring Overhead

`tests/workload_budgets.rs` includes three live PostgreSQL 19 proofs plus three offline unit tests:

- **Acceptable-plan regression detection** (`acceptable_plan_excess_queries_and_excess_bytes_are_detected`): verifies with `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` that both an N+1 primary-key lookup loop (30 queries) and a wide-column `Index Scan` (`ORDER BY id LIMIT 40`, `8,321` PG bytes) execute with `Index Scan`, zero `Seq Scan`, zero `Sort`, and zero temp blocks, yet are caught by the query-count and byte-count budgets.
- **Release boundary and counter reset** (`live_pg_reset_and_deploy_boundary_prevent_historical_misattribution`): triggers real PostgreSQL temporary writes (`1,470,832` bytes under `SET LOCAL work_mem = '64kB'`) in simulated release R1, verifies cross-release windows return `release_boundary_crossed`, verifies a bounded post-deploy window in R2 attributes `0` historical temp bytes, then calls real `pg_stat_reset()` and verifies straddling windows return `counter_reset_detected`.
- **Monitoring overhead** (`monitoring_overhead_is_measured_and_bounded`): compares 10 iterations of direct uninstrumented `read_ticket_page_compact` + empty queue poll against full wire proxy + `pg_stat_database` + lock-wait sampler + memory snapshot + sanitizer. Measured across 3 runs: `baseline = 230.9-304.3 ms`, `instrumented = 315.8-392.2 ms`, `overhead = 7.32-9.09 ms/iter` (`28.9-39.4%`), allocator overhead `+837-917 KiB` across 10 windows (`~84-92 KiB/window`), well under the `50 ms/iter` guard ceiling.

## Running the Guard

Offline unit tests (memory parsers, release/reset boundary logic, privacy sanitizer):

```sh
cd server
cargo test --locked -p checklist-difftest --test workload_budgets
```

Full live PostgreSQL 19 suite against a disposable loopback instance (build in the warm target, run with `CHECKLIST_TEST_DATABASE_URL`, optionally write sanitized JSON via `CHECKLIST_WORKLOAD_OUT_PATH`):

```sh
cd server
CHECKLIST_TEST_DATABASE_URL=postgresql://postgres:postgres@127.0.0.1:55438/postgres \
CHECKLIST_WORKLOAD_OUT_PATH=/path/to/workload-report.json \
  cargo test --locked -p checklist-difftest --test workload_budgets -- --test-threads=1 --nocapture
```

## Production Diagnostics Procedure (Host Step)

Production observation stays strictly read-only and never touches Fleet configuration from this repository. To capture a release-attributed production window without misattributing pre-deploy statement history:

1. Record the running build identity (`diagnostics_summary.service.build_id`, deployed commit, migration version) and take a `start` snapshot with `ssh nalgrove-admin sudo -n /opt/fleet/stacks/checklist/diagnose.sh db-inspect --stats`. Record `pg_stat_statements_info.stats_reset`, `pg_stat_statements_info.dealloc`, and `pg_stat_database.stats_reset`.
2. In parallel on the host, record separated container memory for `checklist-server`, `checklist-postgres`, and `checklist-garage` (`docker stats --no-stream` paired with `/sys/fs/cgroup/.../memory.stat` `file`, `active_file`, `inactive_file`, `anon`, `slab`, `kernel` and process `/proc/<pid>/status` `VmRSS`/`VmHWM`/`RssAnon`/`RssFile`), keeping process RSS, allocator usage, and container file cache distinct.
3. After the observation interval (e.g., 15-60 minutes), take an `end` snapshot with the same command and compute deltas only if `build_id`, `stats_reset`, and `dealloc` are unchanged between `start` and `end`. Discard and restart the window if a deploy or counter reset intervened.
4. Optional Fleet deploy-hook improvement (for the Fleet repository, outside this repo): capture a pre-deploy `diagnose.sh db-inspect --stats` snapshot and record the post-deploy baseline timestamp (or an authorized `pg_stat_statements_reset()` after archival) at the end of `/shared/bin/checklist-deploy` so single-snapshot dashboards also start clean per release.
