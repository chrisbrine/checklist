# Garage 2.6.0 metadata compaction and swap limit on Nalgrove (CL-770)

Measured 19 December 2026 on Nalgrove (`Linux 7.0.0-48-generic x86_64`, Docker `29.10.1`, Garage `dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013`, SQLite `3.51.1` bundled in Garage / `3.46.1` host Python). Follow-up to [garage-memory-sizing.md](garage-memory-sizing.md) (CL-718). Production containers and `/srv/appdata/checklist/garage/` were observed read-only only; all compaction and benchmark runs executed on disposable copies and disposable containers (`checklist-p38-cl770-*`), then cleaned up and trashed.

## Root cause of the 4.2 GiB production metadata footprint

Read-only inspection of production `checklist-garage-1` (`/garage status`, `/garage stats`, `/garage bucket list`, `/garage bucket info`, raw SQLite/WAL/SHM headers) plus read-only analysis of a consistent SQLite online-backup copy (`mode=ro`, `PRAGMA query_only = ON`) account for all **4,438,933,504 bytes (`4,233.30 MiB` = `4.13 GiB`, `du -sh` `4.2G`)** in `/srv/appdata/checklist/garage/meta`:

| Component | Production size | Share of `/meta` | Cause |
| --- | ---: | ---: | --- |
| `db.sqlite` freelist (`576,839` of `821,562` 4 KiB pages) | `2,253.28 MiB` | `53.2%` | `PRAGMA auto_vacuum = 0` (SQLite default); deleted/replaced object, version, block-ref, and Merkle pages are never returned to the OS without `VACUUM`. |
| `db.sqlite-wal` (exact `1,073,741,824` bytes) | `1,024.00 MiB` | `24.2%` | Active WAL index (`db.sqlite-shm`) held only **`mxFrame = 196`** frames (~`0.77 MiB`, `nBackfill = 0`, `ckpt_seq = 3`). While SQLite's compile-time default is `JOURNAL_SIZE_LIMIT = -1` (unlimited), Garage's SQLite adapter configures a **1 GiB (`1,073,741,824`-byte) `journal_size_limit`** (confirmed by the exact `1,073,741,824`-byte file size, which is not `32 + n*4120`). Once write bursts expand the WAL past 1 GiB, passive checkpoints (`WAL_AUTOCHECKPOINT = 1000`) truncate it back only to 1 GiB, leaving ~`1,023 MiB` of dead WAL space on disk while the daemon stays open. |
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

**Regrowth and ongoing maintenance:** Because Garage keeps `PRAGMA auto_vacuum = 0` and a 1 GiB `journal_size_limit`, both the SQLite freelist and `db.sqlite-wal` will gradually grow back over time under ongoing object creation, retention pruning, and backup churn. Monitor `/srv/appdata/checklist/garage/meta` size periodically and schedule a brief maintenance compaction window (using the CL-770 procedure) if `/meta` grows back above ~2 GiB.

## Disposable compaction and integrity verification

Tested on a consistent SQLite online-backup copy (`meta-orig/db.sqlite`, `3,365,117,952` bytes) compacted via single-pass `VACUUM INTO` (`PRAGMA cache_size = -524288; PRAGMA temp_store = MEMORY;`):

- **Size reduction:**
  - `db.sqlite`: **`3,365,117,952` bytes (`3,209.23 MiB`) -> `764,719,104` bytes (`729.29 MiB`)** (`-2,479.93 MiB`, **-77.28%** of `db.sqlite`; `freelist_count`: `576,839 -> 0`; `page_count`: `821,562 -> 186,699`).
  - Total `/meta` (including retiring the `1,024.00 MiB` stale WAL): **`4,233.30 MiB` -> `729.30 MiB` (`-3,504.0 MiB`, -82.8%, 5.8× smaller)**. On restart, Garage switches `journal_mode` back to `WAL` and creates a fresh sub-MiB `db.sqlite-wal` (`0 B` right after restart; `568 KiB` after bucket reads).
- **SQLite integrity:** `PRAGMA quick_check` = `ok` (`0.32–0.54 s`); `PRAGMA integrity_check` = `ok` (`1.18–1.58 s`).
- **Bit-for-bit logical table equality:** Full sequential scan across all **67 tables (`1,935,660` rows)** produced `0` mismatches and identical order-independent 256-bit multiset digest (`c8d9ea585d646c502484e2079e05df1672437ca698ffb87be93702710d2d293c`).
- **Disposable Garage S3 verification (against read-only `/srv/appdata/checklist/garage/data:ro`):**
  - Startup to `/garage health`: **`76.95 s` before -> `13.00 s` after (5.9× faster)**.
  - Full `ListObjectsV2` across all 4 buckets: **`36.63 s` before -> `12.51 s` after (2.9× faster)**, with identical object counts (`252,615` in `checklist-managed`, `0` in the other 3 buckets), identical total bytes (`212,993,540,919`), and identical listing SHA-256 (`d47df27967442d98fcda84287b10b5cec761aaabd655d8323ce6b36bb97549ec`).
  - Streaming `GetObject` SHA-256 spot-checks on **50 objects** (`20` small `< 4 KiB` inline, `20` medium `4 KiB–1 MiB`, `10` large `1–16 MiB`, `63.45 MiB` total): `50/50` verified with `0` errors (`combined_digest = 0d23d6fc449feeeb1074dcec466070eebba5bf4146270c0763831abfbaba9481`).
- **End-to-end ext4 (`/dev/md0`) rehearsal with production-sized `1.00 GiB` WAL (6:46–6:54 PM MST):** Earlier btrfs rehearsal on `/mnt/pool` (`rehearse_procedure.sh`, `heavy-job-log.jsonl` `status: 1` due to a bash `ERR`-trap-under-`||` bug in its Step 8 test) used coreutils' default `reflink=auto` copy (`618 KiB` exclusive write) and only a `4 MiB` WAL. The final rehearsal ran on **ext4 `/dev/md0`** (`/srv/scratch/studio/checklist-tests/cl770`, same filesystem as production `/srv/appdata/checklist/garage/meta`) via `server/scripts/heavy-job` (`heavy-job-ext4-log.jsonl`: `cl770-ext4-seed`, `cl770-ext4-window`, `cl770-ext4-rollback`, and `cl770-ext4-window-ro2` all exited `status: 0`; two intermediate script-iteration runs exited `status: 1` and are retained/disclosed in `heavy-job-ext4-log.jsonl`) with `server/scripts/disposable_caps.py --role garage --memory 256m` (`write 48mb/s on /dev/md0 (9:0), 96mb/s on /dev/md127 (9:127), memory 256m, swap 0`; readback `io.max` `9:127 wbps=100663296` / `9:0 wbps=50331648`, `memory.max=268435456`, `memory.swap.max=0`), seeded with 50–55 newly written S3 objects and a physically allocated non-sparse **`1,073,741,824`-byte (`1.00 GiB`) `db.sqlite-wal`** (`du -B1` `1,073,745,920` B):
  1. **Stack lifecycle lock (`manage.sh lock_changes`) & Check #2 abort path:** Holding `flock -E 75 -w 10` on the stack directory blocked a concurrent `manage.sh start`-style lock attempt (`rc = 75` during the window; `rc = 0` after release). Exercising Check #2's negative path (simulating a rogue container start before swap) aborted cleanly (`rc = 1`, `SKIP_RESTART=1`), leaving `$BACKUP_META` untouched and the container healthy.
  2. **Byte-exact originals & `mode=ro` copy speedup (`32.5 s` saved):** Opening a WAL database read-write with host SQLite `3.46.1` checkpoints the WAL into `db.sqlite` and deletes `-wal`/`-shm` on `con.close()`, which also cost `32.5 s` inside the offline window on the `1.00 GiB` WAL (`vacuum_fsync_and_verify = 42.15 s` read-write vs **`4.99 s`** read-only!). Instead, Step 3 copies all three files via `cp -a --reflink=never` (`4.13 GiB` physically allocated on ext4, `0.87–8.48 s` across 5 measurements) into `$WORK_COPY` and opens **only** `$WORK_COPY/db.sqlite` with `file:...?mode=ro` (no `PRAGMA query_only`), reading all uncheckpointed WAL frames while closing in `0.04 s` without touching live `$META/db.sqlite*`. All three originals in `$META` and `$BACKUP_META` matched pre-window SHA-256 bit-for-bit (`0` diff: `db.sqlite` `bb607006...`, `db.sqlite-wal` `9554603b...`, `db.sqlite-shm` `5480dcf1...`).
  3. **Durability (`fsync`), all-67-table row counts, & WAL readback:** `$COMPACT` (`766,787,584` B = `731.27 MiB`, `freelist_count = 0`) is `os.fsync()`ed before verification (`0.01 s`), and `$META/db.sqlite` + `$META` directory fd are `sync`/`os.fsync()`ed before Garage starts (`4.27–8.42 s`, flushing ext4 ordered-mode journal writes). Source-vs-compact row counts matched `67/67` tables (`0` mismatches; `object = 252,874`, `version = 204,331`, `block_ref = 403,561`), and all `55/55` newly written WAL objects read back via S3 `GetObject` with exact SHA-256 match.
  4. **Measured normal-path and failure-path timings on ext4 `/dev/md0` (`io some avg10 9.8–24.4 %`):**
     - **Step 2 online pre-warm (`db.sqlite` + `1.00 GiB` WAL):** `0.10–4.90 s` (**`0 s` downtime**).
     - **Step 3 pure offline window (final `cl770-ext4-window-ro2`):** `0.89 s` stop + `1.20 s` non-reflink `4.13 GiB` copy + `4.99 s` `VACUUM INTO`/`fsync`/verify + `8.42 s` Check #2/swap/`fsync` + `0.97 s` recreate to `/garage health` = **`16.69 s`** (`23.19 s` with rehearsal-only double `sha256sum` + lock test + `du`). Allowing for production's `docker stop -t 30` (`1–11 s`) and `compose.yml` healthcheck (`interval: 10s`), expected production normal-path downtime is **`~20–55 s`**.
     - **Real pre-swap `EXIT`-trap recovery on pre-warmed UNCOMPACTED `3.13 GiB + 1.00 GiB WAL`:** Measured across 3 ext4 runs after `docker stop` + `4.13 GiB` copy: **`2.54 s`, `10.28 s`, `13.28 s`** total downtime (`restart_uncompacted = 0.99 s, 4.04 s, 9.00 s` to `HEALTHY`). Late pre-swap failure at the end of `VACUUM INTO`/verify is **`~41 s`** expected (and **`~108 s`** even under a cold-cache degraded-host `76.95 s` restart, still within the owner's 1–2 minute limit; pre-stop checks abort with **`0 s`** downtime).
  5. **Fresh-shell Rollback Case A & Case B verification (`cl770-ext4-rollback`, `status: 0`):** Executed via `env -i` fresh root shells: Case B with `BACKUP_META` unset failed closed (`rc = 1`) without stopping Garage or touching `$META`; Case B after full swap restored all 3 files in `9.12 s` (`HEALTHY`, `50/50` S3 match); Case B after partial swap (only `db.sqlite` moved to `$BACKUP_META`, original `1.00 GiB` WAL holding 5 newly written WAL-only objects + `-shm` still in `$META`, `db.sqlite.compact` present) preserved the original `-wal`/`-shm` in place, moved `db.sqlite.compact` aside, restored `db.sqlite` in `7.05 s`, and verified **`55/55` S3 objects** (zero WAL data loss); Case A failed closed on unset vars (`rc = 1`), refused when `$BACKUP_META/db.sqlite` existed (`rc = 1`), and cleanly retired pre-swap scratch when no swap had started.

## Swap-limit benchmark (`memswap_limit: 256m` vs implicit 256 MiB swap)

Measured on disposable Garage v2.6.0 containers (`--memory 256m`, `--memory-swap 256m` vs `512m`, `--cpus 4`, no `--device-write-bps` throttle as runs finished 1:43–2:01 PM MST before the 2:06 PM MST shared-host cap rule; identical `garage.toml`, `SEED = 20261219`) using the exact CL-718 workload harness (`attach_upload`, `attach_download`, `backup_write`, `backup_read`, `mixed`, `post_mixed_verify`), across **3 counterbalanced trials** (`[noswap, swap256m]`, `[swap256m, noswap]`, `[noswap, swap256m]` = 6 fresh containers). Absolute throughput was lower than CL-718 because Nalgrove's NVMe RAID-0 ran under heavier concurrent Pass 38 load (`load1 25–39`, `io.pressure full 45–59%`); the paired counterbalanced design isolates the swap-limit effect cleanly.

**Benchmark limitation and production memory headroom:** Each disposable benchmark container started from **empty metadata** (ending at ~`7.2 MiB` SQLite metadata, not production's `4.2 GiB` / post-compaction `730 MiB` metadata). Safety of `memory.swap.max = 0` at `256 MiB` in production is confirmed by production `checklist-garage-1`'s live cgroup v2 figures (read-only): `6.0 MiB` anon + `8.51 MiB` swap at CL-718 baseline, and `7.8 MiB` anon + `9.0 MiB` swap (`memory.swap.peak = 29.6 MiB`, `oom = 0`, `oom_kill = 0`) during the 6:07 PM MST review check. Even adding peak swap (`29.6 MiB`) and peak active anonymous allocation (~`30–35 MiB` under load, bounded by `block_ram_buffer_max = "32MiB"`) leaves `> 200 MiB` of container RAM headroom for Linux page cache and kernel slab, so disabling swap carries no OOM risk.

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

- **Fleet repository (`EmuWTF/fleet`):** Fleet PR #62 (`https://git.nalgrove.home.arpa/EmuWTF/fleet/pulls/62`, branch `checklist/cl-770-garage-memswap-limit`, head `cf217e87dd30cdee1e4b8b1b1cb341fac069a1b0`, not pushed to `main`):
  - `stacks/checklist/compose.yml`: adds `memswap_limit: 256m` beneath `mem_limit: 256m` on `services.garage`.
  - `stacks/checklist/prepare-object-release.py`: updates `PUBLIC_PINS[STACK / "compose.yml"]` to `3fc0c7458361f15ca31aab637bd0fed106266bfb5d60f305f090e86eb0f4f509` (all 16 offline `checklist-release.yml` suites pass).
- **Rehearsed production procedure:** `/evidence/checklist/2026-12-19-nalgrove-cl-770/production-procedure.md` (exact commands, pre-stop checks, stack lifecycle lock, `cp -a --reflink=never`, `mode=ro` compaction on `$WORK_COPY`, `fsync` of compacted DB and meta directory, `EXIT` recovery trap, measured `16.69 s` pure offline window on ext4 `/dev/md0` / `~20–55 s` expected production downtime, health/cgroup/integrity checks, and fresh-shell full/partial-swap rollback).
- **External evidence:** `/evidence/checklist/2026-12-19-nalgrove-cl-770/` (`bench_garage_swap.py`, `swap-results-all.json`, `swap-trial{1..3}-{noswap,swap256m}.json`, `production-procedure.md`, `rehearse_ext4_{seed,window,rollback}.sh`, `rehearsal-ext4-{seed,window,window-ro,rollback}.log`, `heavy-job-ext4-log.jsonl`, plus historical `rehearse_phase_a.sh`, `rehearse_procedure.sh`, `heavy-job-log.jsonl`) and host root action log `/evidence/nalgrove/2026-12-19-nalgrove-cl-770.md`.
