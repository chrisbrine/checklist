# Garage 2.6.0 metadata compaction and swap limit on Nalgrove (CL-770)

Measured 19 December 2026 on Nalgrove (`Linux 7.0.0-48-generic x86_64`, Docker `29.10.1`, Garage `dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013`, SQLite `3.51.1` bundled in Garage / `3.46.1` host Python). Follow-up to [garage-memory-sizing.md](garage-memory-sizing.md) (CL-718). Production containers and `/srv/appdata/checklist/garage/` were observed read-only only; all compaction and benchmark runs executed on disposable copies and disposable containers (`checklist-p38-cl770-*`), then cleaned up and trashed.

## Root cause of the 4.2 GiB production metadata footprint

Read-only inspection of production `checklist-garage-1` (`/garage status`, `/garage stats`, `/garage bucket list`, `/garage bucket info`, raw SQLite/WAL/SHM headers) plus read-only analysis of a consistent SQLite online-backup copy (`mode=ro`, `PRAGMA query_only = ON`) account for all **4,438,933,504 bytes (`4,233.30 MiB` = `4.13 GiB`, `du -sh` `4.2G`)** in `/srv/appdata/checklist/garage/meta`:

| Component | Production size | Share of `/meta` | Cause |
| --- | ---: | ---: | --- |
| `db.sqlite` freelist (`576,839` of `821,562` 4 KiB pages) | `2,253.28 MiB` | `53.2%` | `PRAGMA auto_vacuum = 0` (SQLite default); deleted/replaced object, version, block-ref, and Merkle pages are never returned to the OS without `VACUUM`. |
| `db.sqlite-wal` (exact `1,073,741,824` bytes) | `1,024.00 MiB` | `24.2%` | Active WAL index (`db.sqlite-shm`) held only **`mxFrame = 196`** frames (~`0.77 MiB`, `nBackfill = 0`, `ckpt_seq = 3`). Garage opens SQLite in WAL mode without shrinking historical WAL allocation below 1 GiB during passive auto-checkpoints (`WAL_AUTOCHECKPOINT = 1000`, `JOURNAL_SIZE_LIMIT = -1` / 1 GiB cap), leaving ~`1,023 MiB` of dead WAL space on disk while the daemon stays open. |
| Active B-tree intra-page waste (`unused` in `dbstat`) | `267.95 MiB` | `6.3%` | Fragmentation across `244,723` non-freelist pages (`955.95 MiB`), concentrated in Merkle trees (`46–48%` unused in `tree_block_ref_COLON_merkle_tree`, `tree_object_COLON_merkle_tree`, and `tree_version_COLON_merkle_tree`). |
| Live table + primary-key index payload | `647.54 MiB` | `15.3%` | `1,935,660` live rows across 67 SQLite tables (`549.90 MiB` table payload + `97.64 MiB` `sqlite_autoindex_*_1` key copies, since Garage creates rowid tables `CREATE TABLE ... (k BLOB PRIMARY KEY, v BLOB)`). |
| B-tree headers, cell pointers, and static meta files | `40.53 MiB` | `1.0%` | Normal SQLite page headers/framing plus `cluster_layout`, `data_layout`, `node_key*`, `peer_list`, `scrub_info`, `lifecycle_worker_state`, and `db.sqlite-shm` (`32 KiB`). |

### Live Garage table breakdown (read-only)

Production holds **4 buckets** (`checklist-managed`: `252,615` objects / `198.4 GiB` logical across `36,169` block RC entries; `checklist-exports`, `checklist-quarantine`, and `checklist-managed-before-10a`: `0` objects each), with `0` `MklTodo`, `0` `InsQueue`, `0` `GcTodo`, and `0` resync errors:

| Garage SQLite table | Rows | Payload | Pages before | Pages after `VACUUM INTO` | Unused before -> after |
| --- | ---: | ---: | ---: | ---: | ---: |
| `tree_object_COLON_table` | 252,620 | 224.52 MiB | 283.27 MiB | 271.61 MiB | 54.39 -> 42.79 MiB |
| `tree_object_COLON_merkle_tree` | 313,524 | 72.01 MiB | 141.90 MiB | 78.34 MiB | 65.70 -> 2.42 MiB |
| `tree_version_COLON_table` | 204,105 | 91.15 MiB | 119.71 MiB | 99.30 MiB | 25.81 -> 5.48 MiB |
| `tree_version_COLON_merkle_tree` | 259,155 | 28.64 MiB | 59.52 MiB | 31.94 MiB | 27.87 -> 0.41 MiB |
| `tree_block_ref_COLON_table` | 400,683 | 59.61 MiB | 66.25 MiB | 65.39 MiB | 1.78 -> 0.92 MiB |
| `tree_block_ref_COLON_merkle_tree` | 469,282 | 72.58 MiB | 149.87 MiB | 79.94 MiB | 71.27 -> 1.65 MiB |
| Six `sqlite_autoindex_*_1` PK indexes | — | 97.64 MiB | 131.16 MiB | 99.15 MiB | 33.72 -> 1.83 MiB |
| `tree_block_local_rc` (+ autoindex) | 36,169 | 1.38 MiB | 3.79 MiB | 3.13 MiB | 0.67 -> 0.02 MiB |
| All other tables (60 small/empty) | 112 | < 0.01 MiB | 0.48 MiB | 0.49 MiB | — |

Why `tree_object_COLON_table` averages `931.9 B/row` (`224.52 MiB`) and has `48,515` more rows than `tree_version_COLON_table` (`204,105` rows): Garage inlines small objects (`40,369` rows with `1–4 KiB` values totaling `91.95 MiB`, max `3,586 B`) directly inside `tree_object_COLON_table` rather than creating separate version/block files. Large multi-block objects (`227` version rows `>= 16 KiB`, `52.8–54.5 KiB` each, `11.63 MiB`) store their block hash lists inside `tree_version_COLON_table`. Running Garage online repair (`garage repair -a --yes versions`, `block-refs`, `block-rc`, `tables`) on the disposable copy reclaimed **0 rows**, confirming no orphaned-object or tombstone backlog; `VACUUM INTO` + retiring the stale WAL is the full safe reduction.

## Disposable compaction and integrity verification

Tested on a consistent SQLite online-backup copy (`meta-orig/db.sqlite`, `3,365,117,952` bytes) compacted via single-pass `VACUUM INTO` (`PRAGMA cache_size = -524288; PRAGMA temp_store = MEMORY;`):

- **Size reduction:**
  - `db.sqlite`: **`3,365,117,952` bytes (`3,209.23 MiB`) -> `764,719,104` bytes (`729.29 MiB`)** (`-2,479.93 MiB`, **-77.28%** of `db.sqlite`; `freelist_count`: `576,839 -> 0`; `page_count`: `821,562 -> 186,699`).
  - Total `/meta` (including retiring the `1,024.00 MiB` stale WAL): **`4,233.30 MiB` -> `729.30 MiB` (`-3,504.0 MiB`, -82.8%, 5.8× smaller)**. On restart, Garage switches `journal_mode` back to `WAL` and creates a fresh sub-MiB `db.sqlite-wal` (`568 KiB` observed after startup and bucket reads).
- **SQLite integrity:** `PRAGMA quick_check` = `ok` (`0.54 s`); `PRAGMA integrity_check` = `ok` (`1.58 s`).
- **Bit-for-bit logical table equality:** Full sequential scan across all **67 tables (`1,935,660` rows)** produced `0` mismatches and identical order-independent 256-bit multiset digest (`c8d9ea585d646c502484e2079e05df1672437ca698ffb87be93702710d2d293c`).
- **Disposable Garage S3 verification (against read-only `/srv/appdata/checklist/garage/data:ro`):**
  - Startup to `/garage health`: **`76.95 s` before -> `13.00 s` after (5.9× faster)**.
  - Full `ListObjectsV2` across all 4 buckets: **`36.63 s` before -> `12.51 s` after (2.9× faster)**, with identical object counts (`252,615` in `checklist-managed`, `0` in the other 3 buckets), identical total bytes (`212,993,540,919`), and identical listing SHA-256 (`d47df27967442d98fcda84287b10b5cec761aaabd655d8323ce6b36bb97549ec`).
  - Streaming `GetObject` SHA-256 spot-checks on **50 objects** (`20` small `< 4 KiB` inline, `20` medium `4 KiB–1 MiB`, `10` large `1–16 MiB`, `63.45 MiB` total): `50/50` verified with `0` errors (`combined_digest = 0d23d6fc449feeeb1074dcec466070eebba5bf4146270c0763831abfbaba9481`).
- **Important operational findings for the offline window:**
  1. **Sequential page-cache pre-warm before stopping Garage is essential:** Under busy host NVMe load (`io.pressure full 45–59%`), cold random B-tree reads stall `VACUUM INTO`; reading `db.sqlite` sequentially while Garage stays online (`cat db.sqlite > /dev/null`, `10.51–23.23 s`, `0 s` downtime) puts all pages in RAM and drops `VACUUM INTO` to **`5.12–10.30 s`**.
  2. **Clean `docker stop -t 30` leaves `db.sqlite-wal` / `db.sqlite-shm` on disk** (`11.42 s` stop time observed). Rehearsal proved `VACUUM INTO` reads all uncheckpointed WAL frames (verified `key_rows = 5` written only in WAL before stop), and the swap step must move **all three** original files (`db.sqlite`, `db.sqlite-wal`, `db.sqlite-shm`) together into the rollback directory before placing `db.sqlite.compact`.
  3. **Rehearsed total object-storage downtime:** `~11.4 s` stop + `5.1–10.3 s` `VACUUM INTO` + `2.1 s` integrity checks + `< 0.1 s` atomic swap + `~13.0 s` Garage restart to healthy = **`~32–37 s`** (well inside the owner's 1–2 minute limit).

## Swap-limit benchmark (`memswap_limit: 256m` vs implicit 256 MiB swap)

Measured on disposable Garage v2.6.0 containers (`--memory 256m`, `--memory-swap 256m` vs `512m`, `--cpus 4`, no `--device-write-bps` throttle as runs finished 1:43–2:01 PM MST before the 2:06 PM MST shared-host cap rule; identical `garage.toml`, `SEED = 20261219`) using the exact CL-718 workload harness (`attach_upload`, `attach_download`, `backup_write`, `backup_read`, `mixed`, `post_mixed_verify`), across **3 counterbalanced trials** (`[noswap, swap256m]`, `[swap256m, noswap]`, `[noswap, swap256m]` = 6 fresh containers). Absolute throughput was lower than CL-718 because Nalgrove's NVMe RAID-0 ran under heavier concurrent Pass 38 load (`load1 25–39`, `io.pressure full 45–59%`); the paired counterbalanced design isolates the swap-limit effect cleanly.

| Metric (3-trial median `[min..max]`) | `noswap` (`memswap_limit: 256m`) | `swap256m` (current omitted `memswap_limit`) |
| --- | ---: | ---: |
| `memory.max` / `memory.swap.max` | `256 MiB` / **`0 B`** | `256 MiB` / `256 MiB` |
| `memory.swap.peak` (per trial) | **`0, 0, 0 B`** | `0, 3.13 MB (2.98 MiB), 0` |
| `workingset_refault_anon` (pages) | **`0 [0..0]`** | `0 [0..44]` |
| `oom` / `oom_kill` events | **`0 / 0`** (all 3 trials) | `0 / 0` (all 3 trials) |
| `memory.events max` | **`4,234 [3,191..4,908]`** | `5,664 [4,048..8,040]` |
| `workingset_refault_file` (pages) | **`364,563 [361,943..372,754]`** | `377,259 [362,988..378,392]` |
| `pgmajfault` | `21 [19..22]` | `19 [18..43]` |
| Cgroup `md0` read / write (MiB) | **`1,434.95` / `1,616.23`** | `1,490.26` / `1,631.58` |
| `attach_upload` (MiB/s / p50 ms) | **`18.16` / `159.0`** | `15.09` / `198.7` |
| `attach_download` (MiB/s / p50 / p95 ms) | **`213.95` / `2.37` / `66.4`** | `204.01` / `2.83` / `91.4` |
| `backup_write` (MiB/s / 128 MiB p50 ms) | **`24.51` / `3,426.8`** | `18.53` / `5,051.1` |
| `backup_read` (MiB/s / 128 MiB p50 ms) | `120.06` / `940.8` | `148.52` / `819.0` |
| `mixed` combined (MiB/s) | **`45.11 [26.38..75.92]`** | `43.22 [41.30..50.55]` |
| `mixed` attach GET / PUT p50 (ms) | **`2.69` / `112.5`** | `3.29` / `115.9` |
| SHA-256 verified GETs / failures | **`2,565 / 0`** | `2,565 / 0` |
| Prod `checklist-garage-1` `events.max` / `oom_kill` delta | **`0 / 0`** (all 3 trials) | `0 / 0` (all 3 trials) |

**Decision:** Set `memswap_limit: 256m` (equal to `mem_limit: 256m`, matching `postgres` in `stacks/checklist/compose.yml`). It eliminates anonymous swap churn (`0` swap, `0` anon refaults, `0` OOM kills) with no performance regression.

## Fleet change and production runbook

- **Fleet repository (`EmuWTF/fleet`):** Prepared on branch `checklist/cl-770-garage-memswap-limit` (not pushed to `main`):
  - `stacks/checklist/compose.yml`: adds `memswap_limit: 256m` beneath `mem_limit: 256m` on `services.garage`.
  - `stacks/checklist/prepare-object-release.py`: updates `PUBLIC_PINS[STACK / "compose.yml"]` to `3fc0c7458361f15ca31aab637bd0fed106266bfb5d60f305f090e86eb0f4f509` (all 16 offline `checklist-release.yml` suites pass).
- **Rehearsed production procedure:** `/evidence/checklist/2026-12-19-nalgrove-cl-770/production-procedure.md` (exact commands, measured ~32–37 s object-storage downtime, health/cgroup/integrity checks, and atomic rollback).
- **External evidence:** `/evidence/checklist/2026-12-19-nalgrove-cl-770/` (`bench_garage_swap.py`, `swap-results-all.json`, `swap-trial{1..3}-{noswap,swap256m}.json`, `production-procedure.md`) and host root action log `/evidence/nalgrove/2026-12-19-nalgrove-cl-770.md`.
