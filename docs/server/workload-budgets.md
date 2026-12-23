# Runtime Workload and Memory Budgets

`checklist-difftest/tests/workload_budgets.rs` adds runtime cost checks alongside the static [SQL plan guard](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691) (`sql_plans`) and end-to-end [workflow timing](workflow-effort-comparison.md) (`workflow_effort_compare`).

Query-plan shape checks catch sequential scans, external sorts, and unindexed filters, but a valid `Index Scan` plan can still regress production through N+1 round trips, wide result payloads, empty queue polling, long transactions, or heap bloat. Runtime workload budgets measure those costs directly on disposable PostgreSQL 19 fixtures and bind every observation window to a self-determined release identity and counter-reset boundaries.

## Release Attribution and Reset Boundaries

On 18 December 2026, production `pg_stat_statements` still showed the superseded backup preseal query (`queryid = 7421542751093763443`, `calls = 9,138`, `temp_blks_written = 76,645,572`) at rank 1 even after the 17 December 19:00 UTC bounded-preseal deploy stopped running it, because `pg_stat_statements_info.stats_reset` was `2026-12-17 04:48:24 UTC` and `pg_stat_database.stats_reset` was `NULL` (`temp_files = 276,445`, `temp_bytes = 1,034,339,274,977`).

To prevent historical work from being misattributed to a current release even when the deploy route builds without `--build-arg CHECKLIST_BUILD_COMMIT`:

- **Self-determined runtime identity (`diagnostics_summary.service`):** `build_id` reads `CHECKLIST_BUILD_COMMIT` when supplied at build time and reports `"development"` when unset (including current production builds until the Fleet deploy runner passes `--build-arg CHECKLIST_BUILD_COMMIT`). Alongside `build_id`, the server always determines and exposes two per-release/per-process fields itself without external build args:
  - `executable_sha256`: 64-character lowercase hex SHA-256 of the running server binary, computed once at server start from `/proc/self/exe` (safe fallback to `std::env::current_exe()` with a recorded reason) and read from cache on `diagnostics_summary` without touching the database connection, matching the deploy record's native binary digest and changing on every compiled release.
  - `started_at`: UTC RFC3339 process start timestamp read from `/proc/self` metadata on Linux (fallback: cached first-init UTC time on non-Linux).
- **Build identity in reports:** Every workload report records `service_version`, `build_commit`, `executable_sha256`, `process_started_at`, `build_profile`, `transfer_edge_sha256` (or explicit `not_bundled_in_dev_build`), `postgres_version`, and `latest_migration` (`public._sqlx_migrations`).
- **Hard invalidation on boundaries (`attribute_window`):** Any window whose `start` and `end` snapshots differ in `executable_sha256`, `process_started_at`, `build_commit`, `service_version`, `postgres_version`, `latest_migration`, `deploy_started_at`, `db_stats_reset`, `pg_stat_statements_reset`, `pg_stat_statements_dealloc`, show counter regression, OR whose `start.observed_at_utc` predates `process_started_at` / `deploy_started_at` returns `invalidated` (`release_boundary_crossed`, `window_predates_process_start`, `counter_reset_detected`, `statement_counter_reset_detected`, or `counter_regression_detected`) with `db_delta = null`.

## Separated Memory Model

Memory reports keep three distinct layers separate so page cache and allocator retention cannot be confused with application heap growth:

1. **Process RSS** (`/proc/self/status` + `/proc/self/smaps_rollup`): `rss_bytes`, `peak_rss_bytes` (`VmHWM`), `rss_anon_bytes`, `rss_file_bytes`, `rss_shmem_bytes`, `pss_bytes`, `pss_anon_bytes`, `pss_file_bytes`, and `private_dirty_bytes`.
2. **Allocator usage** (`CountingAllocator` wrapping `tikv-jemallocator` on Linux): `current_allocated_bytes`, `window_peak_allocated_bytes`, `process_peak_allocated_bytes`, `window_allocated_total_bytes`, allocation/deallocation op counts, plus optional jemalloc arena stats (`_rjem_mallctl`: `allocated`, `active`, `resident`, `mapped`, `retained`). When the binary is compiled without jemalloc's `stats` feature, `jemalloc` is `null` and `unavailable_metrics` records `allocator_jemalloc_stats: jemalloc_stats_disabled`.
3. **Container / cgroup v2 file cache** (`/proc/self/cgroup` -> `/sys/fs/cgroup/<rel>/memory.stat`, `memory.current`, `memory.peak`): `file_bytes`, `active_file_bytes`, `inactive_file_bytes`, `file_mapped_bytes`, `file_dirty_bytes`, `anon_bytes`, `slab_bytes`, and `kernel_bytes`, tagged with a bounded scope enum (`container_root` or `cgroup_v2_leaf`, never raw cgroup paths).

Any missing source (for example `pg_stat_statements` on a disposable instance without `shared_preload_libraries = 'pg_stat_statements'`, or `buffer_reads_per_useful_result` when `useful_results == 0`) is listed explicitly under `unavailable_metrics` with a stable reason string.

## Privacy and Bounded Labels

Reports never contain ticket titles/briefs/notes, secrets, tokens, private keys, host/workspace paths, raw SQL bind arguments, or unbounded project/ticket/session IDs. The harness seeds both a ticket-content canary (`SYNTH_TICKET_CONTENT_CANARY_CL717`) and a raw-argument search canary (`SYNTH_RAW_ARGUMENT_CANARY_CL717`), asserts neither appears anywhere in serialized JSON output, and enforces closed allowlists for `category` (6 classes) and `workflow` (13 IDs).

## Disposable Corpus and Budget Derivation Rule

Fixture corpus `wl_disposable_120t_180m_154j_12o`: 2 projects, 120 tickets (60 queued, 20 active, 40 closed >300 days), 180 messages, 60 events, 12 managed S3 objects (in-process stub + local age-encrypted backup root), 154 completed `storage_jobs`, and 4 queued `worker_jobs`. The template sets `autovacuum_enabled = false` on disposable `checklist.*` leaf tables and runs `VACUUM ANALYZE` before cloning; seeding runs on a dedicated connection that closes after `VACUUM ANALYZE` (including `pg_catalog.pg_statistic` and `pg_catalog.pg_class`). Buffer reads and hits are read per workload backend via PostgreSQL 19 `pg_stat_get_backend_io(pid)` (`object IN ('relation', 'temp relation')`), isolating workload I/O from background autovacuum worker scans while `pg_stat_database` continues tracking commits, temp writes, deadlocks, conflicts, and `stats_reset`.

**Harness-supplied vs row-derived counts:** `useful_results` is counted from returned rows for `read_ticket_page_compact` (50 tasks), `read_browser_rich_tickets` (25 units), `change_feed_initial` (returned changes), `queue_claim_productive` (4 claimed leases), and `backup_preseal_batch` (`counts.encrypted` = 10). For single-operation or refusal scenarios, `useful_results` and `empty_claims` are asserted harness constants: `read_task_context` (1), `claim_work_productive` and `claim_work_lock_wait` (1 succeeded claim, 0 empty), `claim_work_contended` (0 useful, 1 asserted refusal), `change_feed_steady_empty` (0 returned changes), `retention_scan_turn` (1 completed turn), `queue_claim_empty_poll` (0 useful, 5 asserted empty polls), and `backup_incremental_capture` (1 verified capture).

**Uniform derivation rule (`tests/workload_budgets/budget_table.rs`, `const fn derive_budget`):** Every shipped ceiling is derived programmatically from the observed maximum `M` across 5 consecutive runs on the combined Pass 38 rework tree (base `ed433c48` + CL-713 retention proof pass + CL-716 change-feed hydration + sibling Pass 38 reworks through migration `70240`, disposable PG 19.0, debug build):

- **Queries:** `M + 1` (observed variance: `0` across all 5 runs; catches any `+2` query regression).
- **PG DataRow bytes:** `ceil(1.20 * M) + 256` (observed variance: `0-15 B`; every workflow fails on a `2x` byte regression).
- **App payload bytes:** `0` when `M == 0`, else `ceil(1.20 * M) + 256`.
- **Temporary writes:** `0` bytes for all 13 workflows.
- **Buffer reads:** `ceil(1.25 * M) + 64` (observed per-backend variance: `0-24` buffers, `<= 2.1%`; every workflow fails on a `2x` buffer regression).
- **Buffer reads per useful result:** `ceil_1dp(max_buffer_reads / useful_results)` when `useful_results > 0`, else `null` (`zero_useful_results`).
- **Empty claims:** exact scenario count (`1` contended claim, `5` empty queue polls, `0` elsewhere).
- **Max transaction duration:** `3 * ceil(M_ms) + 200 ms` (absorbs debug-build and shared-host jitter).
- **Lock wait:** `0 ms` on uncontended workflows; `3 * M + 200 ms` (`374 ms`) on the intentional 80 ms `claim_work_lock_wait` probe.
- **Window peak allocator bytes:** `(ceil(1.50 * M_kib) + 512) KiB` (observed variance `<= 444 KiB`).

| Workflow | Category | 5-Run `q` | Budget `q` | 5-Run PG B | Budget PG B | 5-Run Buf | Budget Buf | Budget Buf/r | 5-Run Peak Alloc | Budget Peak Alloc |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `read_ticket_page_compact` | `reads` | 10 | <= 11 | 17,453 | <= 21,200 | 129 | <= 226 | <= 4.6 | 827-847 KiB | <= 1,783 KiB |
| `read_task_context` | `reads` | 23 | <= 24 | 5,750-5,752 | <= 7,159 | 1,139-1,163 | <= 1,518 | <= 1,518.0 | 802-829 KiB | <= 1,756 KiB |
| `read_browser_rich_tickets` | `reads` | 14 | <= 15 | 28,216-28,231 | <= 34,134 | 223 | <= 343 | <= 13.8 | 1,119-1,122 KiB | <= 2,195 KiB |
| `claim_work_productive` | `claims` | 70 | <= 71 | 6,575-6,578 | <= 8,150 | 2,971-2,985 (CL-803 L3-only, down from CL-769 dual write 4,143-4,166; restored pre-L3 baseline 2,741) | <= 3,491 | <= 3,491.0 | 908-933 KiB | <= 1,876 KiB |
| `claim_work_contended` | `claims` | 49 | <= 50 | 4,944 | <= 6,189 | 321-323 | <= 468 | n/a | 897-923 KiB | <= 1,868 KiB |
| `claim_work_lock_wait` | `claims` | 70 | <= 71 | 6,563-6,578 | <= 8,150 | 1,054-1,060 (CL-803 L3-only, -36% vs pre-L3 1,650-1,662) | <= 2,142 | <= 2,142.0 | 923-932 KiB | <= 1,882 KiB |
| `change_feed_initial` | `change_feeds` | 18 | <= 19 | 2,930-2,932 | <= 3,775 | 441-442 | <= 617 | <= 308.5 | 914-917 KiB | <= 1,861 KiB |
| `change_feed_steady_empty` | `change_feeds` | 15 | <= 16 | 1,519 | <= 2,079 | 95 | <= 183 | n/a | 910-920 KiB | <= 1,853 KiB |
| `retention_scan_turn` | `retention` | 17 | <= 18 | 409 | <= 747 | 1,169-1,171 | <= 1,468 | <= 1,468.0 | 910-913 KiB | <= 1,871 KiB |
| `queue_claim_productive` | `background_queues` | 24 | <= 25 | 1,040 | <= 1,504 | 150 | <= 252 | <= 63.0 | 914-916 KiB | <= 1,864 KiB |
| `queue_claim_empty_poll` | `background_queues` | 20 | <= 21 | 460 | <= 808 | 368 | <= 524 | n/a | 916-917 KiB | <= 1,864 KiB |
| `backup_preseal_batch` | `backups` | 24 | <= 25 | 1,970 | <= 2,620 | 682-691 | <= 921 | <= 92.1 | 2,312-2,930 KiB | <= 4,534 KiB |
| `backup_incremental_capture` | `backups` | 175 | <= 176 | 14,617 | <= 17,797 | 2,597-2,624 (CL-803 L3-only, below pre-L3 2,668-2,678 and CL-769 dual write 3,611-3,620) | <= 3,412 | <= 3,412.0 | 1,463-1,497 KiB | <= 2,717 KiB |

CL-803 retires `epic_incoming_refs` and restores the pre-L3 `budget_table.rs` ceilings (`<= 3,491` for `claim_work_productive` and `<= 3,412` for `backup_incremental_capture`). On the steady-state warm claim (`claim_work_lock_wait`), L3-only drops buffers by 36% (`1,054-1,060` vs pre-L3 `1,650-1,662`), and `backup_incremental_capture` drops below pre-L3 (`2,597-2,624` vs `2,668-2,678`). `claim_work_productive` runs first on a cold backend and creates two shapes (`attempts` and `events`) absent from the seeded fixture, so one-time relcache and shape-creation touches leave it at `2,971-2,985` (506-520 buffers under the restored `3,491` ceiling and 1,181-1,195 below CL-769 dual write).

## Shipped-Budget Negative Proofs and Monitoring Overhead

`tests/workload_budgets.rs` includes three live PostgreSQL 19 proofs plus four offline unit tests:

- **Acceptable-plan regression detection against shipped ceilings** (`acceptable_plan_excess_queries_and_excess_bytes_are_detected`): verifies via `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` that every injected query executes with `Index Scan`, zero `Seq Scan`, zero `Sort`, and zero temp blocks, then evaluates the real workflow plus injected regression directly against `find_budget(...)` from `WORKFLOW_BUDGETS`:
  1. Real `read_task_context` + 10 PK lookups (`33 > 24` shipped `queries` ceiling).
  2. Real `read_ticket_page_compact` + 40-row wide `Index Scan` (`25,774 > 21,200` shipped `pg_result_bytes` ceiling).
  3. Real `retention_scan_turn` + 154-row `storage_jobs` `Index Scan` (`11,966 > 747` shipped `pg_result_bytes` ceiling).
- **Release boundary and counter reset** (`live_pg_reset_and_deploy_boundary_prevent_historical_misattribution`): triggers real PostgreSQL temporary writes (`1,470,832` bytes under `SET LOCAL work_mem = '64kB'`) in simulated release R1 while keeping `build_commit = "development"` constant on both R1 and R2; verifies changing `executable_sha256` / `process_started_at` invalidates cross-release windows (`release_boundary_crossed`), verifies a window starting before `process_started_at` is refused (`window_predates_process_start`), verifies a bounded post-deploy window in R2 attributes `0` historical temp bytes, and verifies real `pg_stat_reset()` invalidates straddling windows (`counter_reset_detected`).
- **Monitoring overhead** (`monitoring_overhead_is_measured_and_bounded`, and included directly in `monitoring_overhead` of the main sanitized JSON report): compares 10 iterations of direct uninstrumented `read_ticket_page_compact` + empty queue poll against full fixture instrumentation (wire proxy + `pg_stat_force_next_flush` + start/end `pg_stat_database` + `pg_stat_get_backend_io` snapshots + 5 ms lock-wait sampler + `/proc` + cgroup reads + sanitizer). Across the 5 combined-tree calibration runs, measured signed delta ranged from `+2.26 ms/iter` (`+7.8%`) to `+16.72 ms/iter` (`+62.6%`) with `+847-1,047 KiB` allocator delta across 10 windows (`~85-105 KiB/window`); across all 14 live runs (including 5 `ed433c48` runs `5.61-9.56 ms/iter` / `24.3-39.1%`, 3 earlier calibration runs down to `-4.51 ms/iter` / `-11.7%` under host jitter, and 1 independent reviewer run at `10.22 ms/iter` / `43.7%`), observed delta spanned `-4.51 to +16.72 ms/iter` (`-11.7%` to `+62.6%`), well under the `50 ms/iter` guard ceiling. This measures **per-window fixture harness overhead**, not production runtime overhead (production runs neither the wire relay nor per-request `pg_stat` snapshots).

## Running the Guard

Offline unit tests (memory parsers, release/reset boundary logic, shipped-budget doubling checks, privacy sanitizer):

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

Production observation stays strictly read-only and requires no Fleet repository changes. Because the current Fleet deploy runner builds without `--build-arg CHECKLIST_BUILD_COMMIT`, `diagnostics_summary.service.build_id` reports `"development"` until that follow-up is made; production windows therefore bind to the server's self-determined `executable_sha256` and `started_at`:

1. Record `start_time_utc`, `diagnostics_summary.service.executable_sha256`, `diagnostics_summary.service.started_at`, `build_id`, and `latest_migration` (`public._sqlx_migrations`), and take a `start` DB snapshot with `ssh nalgrove-admin sudo -n /opt/fleet/stacks/checklist/diagnose.sh db-inspect --stats` (recording `pg_stat_statements_info.stats_reset`, `pg_stat_statements_info.dealloc`, and `pg_stat_database.stats_reset`). Verify `start_time_utc >= started_at`; if not, restart the window after the current server start.
2. In parallel on the host, record separated container memory for `checklist-server`, `checklist-postgres`, and `checklist-garage` (`docker stats --no-stream` paired with `/sys/fs/cgroup/.../memory.stat` `file`, `active_file`, `inactive_file`, `anon`, `slab`, `kernel` and process `/proc/<pid>/status` `VmRSS`/`VmHWM`/`RssAnon`/`RssFile`), keeping process RSS, allocator usage, and container file cache distinct.
3. After the observation interval (e.g., 15-60 minutes), re-read `diagnostics_summary.service` and take an `end` DB snapshot with the same command. **Refuse and discard the window** if any of `executable_sha256`, `started_at`, `build_id`, `latest_migration`, `stats_reset`, or `dealloc` changed between `start` and `end`, OR if `start_time_utc < end.service.started_at` (which catches any deploy or server restart inside the window even when `build_id == "development"` and `pg_stat_statements` was not reset).
4. Optional Fleet deploy-hook follow-up (outside this repo): pass `--build-arg CHECKLIST_BUILD_COMMIT=<sha>` in `/opt/fleet/stacks/checklist/deploy_runner.py`, and optionally archive a pre-deploy `diagnose.sh db-inspect --stats` snapshot at the end of `/shared/bin/checklist-deploy`.
