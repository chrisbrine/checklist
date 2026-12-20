# Garage 2.6.0 memory sizing on Nalgrove (CL-718)

Measured 19 December 2026 on Nalgrove (`Linux 7.0.0-48-generic x86_64`, Ryzen AI Max+ 395 / 32 threads, 59 GiB RAM with 44 GiB available, 5× NVMe RAID-0 `/dev/md0`, Docker 29.10.1). All active tests ran on disposable containers (`checklist-p38-cl718-garage-{256m,384m,512m}`) against loopback `127.0.0.1:55440` with scratch data under `/srv/scratch/studio/checklist-p38-cl718/` (removed and trashed after measurement). Production `checklist-garage-1` and `checklist-garage-tls-1` were observed read-only and left unchanged.

## Recommendation

**Retain the current 256 MiB ceiling for Checklist transfer performance; do not raise to 512 MiB.** Production configuration remains unchanged.

Measured trade-offs behind this recommendation:

1. **No OOM risk and tiny anonymous working set at 256 MiB.** Across 9 independent zero-swap container runs (`--memory-swap` equal to `--memory`, 3 trials per limit, 7,695 SHA-256-verified GETs, 0 errors), Garage recorded **0 `oom`**, **0 `oom_kill`**, and **0 `workingset_refault_anon`** events. Garage's anonymous memory stays bounded by `block_ram_buffer_max = "32MiB"` plus runtime overhead (**5.5–9.9 MiB** idle, **29.5–34.6 MiB** median peak under load, **7.9–8.2 MiB** settled), with **10.1–15.7 MiB** peak kernel/slab. The remaining **93–96%** of the container memory budget is Linux page cache (`file`), so cumulative `memory.events max` hits are normal page-cache ceiling enforcement rather than an anonymous-memory leak.
2. **Raising the ceiling does not materially improve Checklist write, backup, or end-to-end service transfers.** Attachment uploads and sequential backups are governed by `metadata_fsync = true`, `data_fsync = true`, and NVMe I/O (`io.pressure full` is **6–100×** larger than `memory.pressure full`). Even at 256 MiB, total cgroup `memory.pressure full` across an entire active run (~20 s, ~2.8 GiB transferred) was **29.8 ms** (~0.15% of active time, consistent with production's 48.9 s over 4 days = **0.014%** of uptime), and loopback attachment downloads already ran at **687 MiB/s** (`2.82 ms` p50, `25.9 ms` p95) — far above Tailscale, `checklist-transfer-edge`, and client bottlenecks.
3. **384 MiB is the measured knee if reducing NVMe read amplification is later desired.** Raising `256 -> 384 MiB` (+128 MiB, 0.2% of host RAM) cut repeated attachment-download NVMe reads and file refaults by **81.3%** (`525.2 -> 98.4 MiB`), cut attachment-download `events.max` by **89.6%** (`1,355 -> 141`), lowered attachment-download p50 (`2.82 -> 2.06 ms`) and p99 (`116.7 -> 85.7 ms`), and cut cumulative NVMe reads across the whole suite by **36.6%** (`1,441.6 -> 913.9 MiB`). Raising `384 -> 512 MiB` showed diminishing returns: it eliminated `attach_download` direct reclaim (`0` `events.max`, `845.8 MiB/s` median), but large sequential backups (128 MiB here; up to 2.15 GB / 2.00 GiB in production) still overflow 512 MiB, and host-wide `kswapd` reclaimed inactive file pages from the 512 MiB cgroup regardless.
4. **Two production observations matter more than a 256 -> 512 MiB bump:**
   - **Production SQLite metadata size (4.2 GiB):** Read-only inspection of `/srv/appdata/checklist/garage/meta` showed `db.sqlite` = **3.13 GiB** (`3,365,117,952` bytes) and `db.sqlite-wal` = **1.00 GiB** (`1,073,741,824` bytes) alongside 12 GiB of data across 35,498 block files. A 4.2 GiB SQLite metadata store exceeds 256, 384, and 512 MiB by **8–16×** and is the primary driver of production's 127.83 GB `md0` read amplification (vs 19.14 GB written). Investigate SQLite metadata growth/checkpointing separately before raising Garage's memory limit.
   - **Implicit swap in production Compose:** `/opt/fleet/stacks/checklist/compose.yml` sets `mem_limit: 256m` without `memswap_limit`, so Docker grants 256 MiB of swap (`memory.swap.max = 268435456`). Production currently holds **8.51 MiB** of swapped Garage anonymous pages (`79,080` `workingset_refault_anon` events). If an operator later adopts 384 MiB (or keeps 256 MiB), pairing it with `memswap_limit` equal to `mem_limit` prevents anonymous swap churn with zero OOM risk observed in testing.
   - Follow-up metadata compaction and swap-limit measurements are documented in [garage-metadata-maintenance.md](garage-metadata-maintenance.md) (CL-770).

## Production baseline (read-only)

Observed on 19 December 2026 (uptime 4 days for `checklist-garage-1`, 15 hours for `checklist-garage-tls-1`):

| Metric | Production `checklist-garage-1` |
| --- | ---: |
| Image | `dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013` |
| Config (`garage.toml`) | `db_engine = "sqlite"`, `metadata_fsync = true`, `data_fsync = true`, `replication_factor = 1`, `block_ram_buffer_max = "32MiB"`, default `block_size = 1MiB`, default zstd level 1, `RUST_LOG=off` |
| Cgroup limits | `memory.max = 256 MiB`, `memory.swap.max = 256 MiB` (implicit Docker 2× swap), no CPU cap |
| Current / peak memory | `54.47 MiB` current (`6.0 MiB` anon, `34.6 MiB` file, `13.9 MiB` kernel/slab) / `266.0 MiB` peak; `8.51 MiB` swap |
| `memory.events` | `max = 371,445`, `low = 94,869`, `high = 0`, `oom = 0`, `oom_kill = 0`, `sock_throttled = 115,159` |
| Reclaim & refaults | `workingset_refault_file = 11,785,913` (~45.0 GiB), `workingset_refault_anon = 79,080`, `pgscan_direct = 25,301,745`, `pgsteal_direct = 25,217,248`, `pgmajfault = 54,730` |
| Cumulative PSI (4 days) | `memory.pressure full = 48.94 s` (0.014%), `io.pressure full = 438.91 s` (0.127%) |
| Disk I/O (`md0`, `9:0`) | `127.83 GB` read / `19.14 GB` written (note: `docker stats` displays `256GB / 38.3GB` because it sums `md0` and its 5 underlying NVMe devices) |
| On-disk footprint | `meta = 4.2 GiB` (`db.sqlite` 3.13 GiB + `db.sqlite-wal` 1.00 GiB), `data = 12 GiB` (35,498 block files) |

`checklist-garage-tls-1` (`caddy:2.11.9-alpine`) had no memory limit (`19.08 MiB` current, `87.78 MiB` peak, `0` `memory.events`).

## Production object mix (aggregate metadata)

Derived via read-only aggregate SQL (`diagnose.sh db-inspect`, no names, keys, or contents) over `checklist.objects` (`state = 'available'`) on 19 December 2026:

| Role / kind | Objects | Total bytes | p50 | p95 | Max | Distribution notes |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `managed` / `attachment` | 6,819 | 9.30 GB | 35.0 KiB | 4.49 MiB | 213.2 MB (203.3 MiB) | 43.8% `<16 KiB`, 24.2% `16–256 KiB`, 16.1% `256 KiB–1 MiB`, 10.5% `1–4 MiB`, 3.8% `4–16 MiB`, 1.6% `>=16 MiB` |
| `managed` / `source_capture` | 236,352 | 95.25 GB | 8.95 KiB | 46.5 KiB | 738.0 MB (~703.8 MiB) | 97.5% `<64 KiB` by count; 110 archives `>=256 MiB` hold 80.0 GB (7-day p50 = 53.9 MiB) |
| `operator_recovery` / `backup` | 148 | 44.02 GB | 139.7 MB (133.2 MiB) | 1.95 GB (1.82 GiB) | 2.15 GB (2.00 GiB) | 60 manifests `<1 KiB` + 70 objects `64–256 MiB` + 18 objects `>=256 MiB` (`age`-encrypted) |

## Benchmark setup

- **Versions:** Garage `v2.6.0` (`dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013`), Docker `29.10.1`, Linux `7.0.0-48-generic`, Python `3.14.4`, `boto3`/`botocore` `1.40.72` (SigV4 path-style S3 over loopback `127.0.0.1:55440`).
- **Container config:** Exact replica of production `garage.toml` (`db_engine = "sqlite"`, `metadata_fsync = true`, `data_fsync = true`, `replication_factor = 1`, `block_ram_buffer_max = "32MiB"`, `RUST_LOG=off`, `--log-driver none`). Single-node layout (`zone=nalgrove`, `capacity=10GB`). Resource caps: `--memory 256m|384m|512m`, `--memory-swap` equal to `--memory` (0 swap), `--cpus 4`.
- **Counterbalanced Latin-square schedule (3 trials × 3 limits = 9 fresh containers):** Trial 1 `[256m, 384m, 512m]`, Trial 2 `[384m, 512m, 256m]`, Trial 3 `[512m, 256m, 384m]`, with a 5 s settle between containers and a host load guard (`load1 > 16` or `healthz > 500 ms` pauses 10 s; triggered once before Trial 3 `512m` `post_mixed_verify` at `load1 = 16.7`).
- **Deterministic payloads (`seed = 20261219`):** Every 1 MiB chunk starts with a unique 64-byte object/chunk header so Garage's BLAKE2b block deduplication cannot collapse distinct objects. Small attachments (`8 KiB`, `64 KiB`) use ~3:1 compressible markdown text; `512 KiB` uses 50/50 text+random; `>=2 MiB` attachments and `128 MiB` backups use incompressible random bytes (`age`/media-like). Final on-disk corpus per run: `data = 1,238.31 MiB` (1,556 block files), `meta = 7.15–7.19 MiB` (`db.sqlite` ~3.15 MiB + `db.sqlite-wal` ~3.98 MiB).
- **Phases per container (identical across all 9 runs):**
  - **Idle baseline:** 10 s post-init settle (cgroup + host PSI + production `healthz` probes).
  - **Warmup (excluded from measured summaries):** 20 PUTs + 20 SHA-256-verified GETs (`12×8 KiB`, `4×64 KiB`, `2×512 KiB`, `2×2 MiB`, concurrency 4).
  - **Attachment upload (`attach_upload`):** 300 unique PUTs (`132×8 KiB`, `72×64 KiB`, `48×512 KiB`, `30×2 MiB`, `12×8 MiB`, `6×32 MiB` = **377.53 MiB**), shuffled with fixed seed, concurrency 4.
  - **Attachment download (`attach_download`):** 2 full shuffled passes over the 300-object corpus (**600 GETs, 755.06 MiB**), concurrency 4, streaming SHA-256 verified.
  - **Backup write (`backup_write`):** 4 × 128 MiB sequential multipart uploads (16 MiB parts) + 4 × 512 B manifests (**512.00 MiB**), concurrency 1.
  - **Backup read (`backup_read`):** 4 × 128 MiB + 4 × 512 B sequential GETs (**512.00 MiB**), concurrency 1, streaming SHA-256 verified.
  - **Mixed (`mixed`):** 6 concurrent workers — 3 attachment readers (150 GETs from corpus, ~188 MiB, SHA-256 verified) + 2 attachment writers (75 new PUTs using the same production size mix, ~103 MiB) + 1 backup worker (2 × 128 MiB multipart PUTs + 2 × 128 MiB verified GETs = 512 MiB).
  - **Post-mixed integrity verify:** 75 GETs verifying SHA-256 of every mixed-phase attachment upload (concurrency 4).
- **Telemetry:** Cgroup v2 `memory.current`, `memory.peak`, `memory.stat`, `memory.events`, `memory.pressure`, `io.pressure`, and `io.stat` (`9:0` `md0` only) sampled every 1 s plus exact phase-boundary deltas; host `/proc/pressure/{memory,io,cpu}`, `/proc/loadavg`, and production `GET https://checklist-web.nalgrove.home.arpa:8444/healthz` sampled every 2 s. Percentiles use nearest rank.

## Results

All tables report **3-trial medians** with `[min..max]` ranges across the 3 counterbalanced trials.

### Workload throughput and latency

| Phase / stream | Samples / trial | Metric | 256 MiB | 384 MiB | 512 MiB |
| --- | ---: | --- | ---: | ---: | ---: |
| `attach_upload` (c=4, 377.5 MiB) | 300 PUT | Throughput (MiB/s) | 95.76 [84.31..209.98] | 110.93 [88.31..210.95] | 132.48 [65.20..136.45] |
| | | p50 / p95 (ms) | 26.17 / 120.33 | 16.79 / 113.73 | 19.67 / 91.97 |
| `attach_download` (c=4, 755.1 MiB) | 600 GET | Throughput (MiB/s) | 687.02 [579.82..765.80] | 723.40 [697.88..974.43] | 845.82 [662.68..848.16] |
| | | p50 / p95 / p99 (ms) | 2.82 / 25.91 / 116.65 | 2.06 / 26.24 / 85.73 | 2.48 / 20.22 / 95.96 |
| `backup_write` (c=1, 512.0 MiB) | 4×128 MiB | Throughput (MiB/s) | 83.76 [75.19..145.66] | 135.93 [95.65..136.10] | 68.84 [48.13..145.35] |
| | | 128 MiB p50 / p95 (ms) | 997.4 / 1,842.2 | 743.9 / 1,198.2 | 1,571.2 / 1,896.9 |
| `backup_read` (c=1, 512.0 MiB) | 4×128 MiB | Throughput (MiB/s) | 176.06 [138.41..229.36] | 259.90 [196.51..284.87] | 167.78 [167.62..309.29] |
| | | 128 MiB p50 / p95 (ms) | 707.0 / 835.0 | 455.9 / 562.2 | 631.9 / 887.6 |
| `mixed` combined (6 workers) | 229 ops | Combined (MiB/s) | 151.61 [97.59..231.00] | 254.55 [146.76..272.48] | 129.00 [111.61..224.41] |
| `mixed` attach GET (c=3) | 150 GET | Tput / p50 / p95 | 231.4 / 4.47 / 32.78 | 227.6 / 3.50 / 34.07 | 209.3 / 3.16 / 32.34 |
| `mixed` attach PUT (c=2) | 75 PUT | Tput / p50 / p95 | 50.3 / 27.79 / 220.91 | 73.5 / 21.67 / 97.85 | 43.4 / 34.93 / 198.71 |
| `mixed` backup PUT (c=1) | 2×128 MiB | Tput / p50 (ms) | 70.2 / 1,332.7 | 109.4 / 829.9 | 52.9 / 1,572.2 |
| `mixed` backup GET (c=1) | 2×128 MiB | Tput / p50 (ms) | 209.4 / 599.8 | 402.9 / 219.2 | 288.5 / 329.4 |

Note on the `384 MiB` backup and `mixed` medians: although `384 MiB` medians appear 48–68% higher than `256 MiB` for `backup_write`, `backup_read`, and `mixed` (while `512 MiB` is at or below `256 MiB`), those gaps reflect ambient host NVMe I/O noise rather than a page-cache effect. `backup_read` still read `480.8–507.1 MiB` from `md0` at every memory limit (nearly the full `512 MiB` payload), the ordering across limits is non-monotonic (`384m > 256m >= 512m`), and per-trial ranges overlap widely (`backup_write` `48.1–145.7 MiB/s`, `backup_read` `138.4–309.3 MiB/s`).

Per-size attachment medians (`p50 / p95` ms, 3-trial median):

| Size | `attach_upload` 256m | `attach_upload` 384m | `attach_upload` 512m | `attach_download` 256m | `attach_download` 384m | `attach_download` 512m |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 KiB | 20.24 / 62.94 | 13.07 / 55.57 | 14.14 / 49.09 | 2.11 / 4.85 | 1.66 / 3.35 | 1.93 / 4.33 |
| 64 KiB | 21.69 / 63.20 | 13.90 / 86.61 | 19.67 / 59.30 | 2.36 / 4.36 | 1.85 / 3.92 | 2.06 / 4.46 |
| 512 KiB | 28.37 / 62.37 | 18.83 / 75.58 | 20.00 / 59.58 | 4.32 / 9.48 | 3.13 / 11.07 | 3.54 / 8.41 |
| 2 MiB | 37.99 / 112.54 | 36.42 / 89.66 | 31.70 / 96.53 | 9.17 / 19.21 | 7.38 / 22.30 | 8.88 / 15.52 |
| 8 MiB | 120.33 / 265.19 | 98.91 / 246.58 | 96.70 / 601.35 | 29.29 / 58.13 | 23.27 / 59.11 | 24.80 / 49.47 |
| 32 MiB | 512.57 / 1,094.68 | 476.24 / 918.21 | 359.22 / 526.34 | 116.65 / 147.03 | 71.92 / 173.20 | 95.96 / 142.85 |

### Memory breakdown, pressure stalls, refaults, reclaim, OOM and integrity

Cumulative per container run (3-trial median `[min..max]`):

| Metric | 256 MiB | 384 MiB | 512 MiB |
| --- | ---: | ---: | ---: |
| `memory.peak` (MiB) | 256.16 [256.00..257.73] | 384.47 [384.09..384.55] | 512.39 [512.17..512.40] |
| Peak `anon` / settled `anon` (MiB) | 30.32 [21.11..32.15] / 8.17 | 34.61 [20.60..46.10] / 7.87 | 29.46 [19.69..38.33] / 8.07 |
| Peak `file` cache / settled `file` (MiB) | 238.26 / 232.49 | 363.09 / 359.49 | 492.12 / 455.80 |
| Peak `kernel` (incl. slab) (MiB) | 10.11 [10.11..13.39] | 15.54 [10.88..15.66] | 10.30 [9.93..15.75] |
| `memory.events max` | 3,868 [2,792..6,981] | 3,509 [1,205..3,841] | 716 [241..1,699] |
| `memory.events oom` / `oom_kill` | 0 / 0 (all 3 trials) | 0 / 0 (all 3 trials) | 0 / 0 (all 3 trials) |
| `memory.events sock_throttled` | 0 [0..74,434] | 0 [0..0] | 0 [0..20,791] |
| `workingset_refault_file` (pages) | 368,133 [360,944..381,859] | 232,337 [221,171..295,968] | 311,002 [203,336..322,599] |
| `workingset_refault_anon` (pages) | 0 [0..0] | 0 [0..0] | 0 [0..0] |
| `pgscan` / `pgsteal` (pages) | 635,207 / 632,969 | 463,153 / 463,126 | 520,503 / 518,251 |
| `pgsteal_direct` (pages) | 310,854 [252,100..569,606] | 405,342 [130,018..422,623] | 82,126 [80,666..225,817] |
| `pgsteal_kswapd` (pages) | 335,771 [54,197..380,869] | 57,784 [29,277..398,363] | 436,125 [179,861..500,759] |
| `pgmajfault` | 3 [2..3] | 3 [2..7] | 3 [3..7] |
| Cgroup `memory.pressure` `full` (ms) | 29.78 [20.34..106.95] | 61.86 [37.14..134.50] | 30.79 [23.14..78.77] |
| Cgroup `io.pressure` `full` (ms) | 549.86 [324.45..938.09] | 397.67 [302.80..696.67] | 954.78 [396.35..994.00] |
| Cgroup `md0` disk read (MiB) | 1,441.60 [1,414.60..1,496.22] | 913.88 [869.32..1,158.76] | 1,220.03 [804.65..1,263.79] |
| Cgroup `md0` disk write (MiB) | 1,605.52 [1,605.17..1,606.01] | 1,605.63 [1,605.39..1,605.64] | 1,605.77 [1,605.50..1,613.41] |
| SHA-256 verified GETs / failures / S3 errors | 2,565 / 0 / 0 | 2,565 / 0 / 0 | 2,565 / 0 / 0 |

Focused `attach_download` cgroup behavior (where working set = 377.5 MiB vs usable file cache):

| `attach_download` metric | 256 MiB | 384 MiB | 512 MiB |
| --- | ---: | ---: | ---: |
| `memory.events max` | 1,355 [1,281..1,701] | 141 [109..142] | 0 [0..0] |
| `workingset_refault_file` (pages) | 134,444 [123,928..145,602] | 25,195 [19,868..79,151] | 75,434 [24,467..81,847] |
| `pgsteal_direct` (pages) | 105,282 [101,200..121,121] | 18,094 [8,246..23,110] | 0 [0..0] |
| Cgroup `memory.pressure` `full` (ms) | 0.85 [0.83..1.88] | 0.30 [0.12..0.43] | 0.00 [0.00..0.00] |
| Cgroup `md0` disk read (MiB) | 525.17 [484.09..568.76] | 98.42 [77.61..309.18] | 294.66 [95.57..319.71] |

Why `512m` showed `pgsteal_kswapd = 436,125` and `75,434` `attach_download` refaults in Trials 2–3 despite **0** `events.max` and **0** `pgsteal_direct`: concurrent sibling Pass 38 workloads on the host drove host-wide `kswapd`, which reclaimed inactive clean file pages from the 512 MiB container even below its own `memory.max` (in Trial 1, when `kswapd` was lower, `512m` had the lowest disk read of all runs at `804.65 MiB`). Without a `memory.low` floor, raising `memory.max` alone does not shield Garage's file cache from host-level `kswapd`.

### Impact on host and other services

- **Production web `/healthz` (`https://checklist-web.nalgrove.home.arpa:8444/healthz`):** 100% HTTP `204` across all probes (14/14 pre-trial baselines + 106/106 probes during active benchmark phases).
  - Pre-trial baselines: Trial 2 p50 `21.69 ms` / p95 `40.93 ms`; Trial 3 p50 `22.01 ms` / p95 `95.85 ms`.
  - During active benchmark phases (median of per-phase p50 / p95): `256m` = `13.67 / 18.85 ms` (`37/37` ok, max p95 `106.29 ms`); `384m` = `13.69 / 16.24 ms` (`30/30` ok, max p95 `32.45 ms`); `512m` = `13.26 / 13.98 ms` (`39/39` ok, max p95 `94.29 ms`). No measurable degradation across any limit.
- **Production `checklist-garage-1`:** `0` `events.max` delta and `0` `oom_kill` delta across all 9 runs; current memory stayed within `65.2–89.7 MiB`.
- **Host PSI across active phases (3-trial median):** `256m` `memory_full = 108.8 ms`, `io_full = 894.9 ms`, `cpu_some = 231.2 ms`; `384m` `memory_full = 185.8 ms`, `io_full = 577.8 ms`, `cpu_some = 90.9 ms`; `512m` `memory_full = 224.3 ms`, `io_full = 1,091.0 ms`, `cpu_some = 124.2 ms`. Differences tracked ambient host load (`load1` 9.4–16.7 from concurrent Pass 38 builds/tests) rather than the Garage memory limit.

## Limitations of the test environment

1. **Metadata footprint gap (7.2 MiB vs 4.2 GiB):** Each disposable container started empty and ended with `7.15–7.19 MiB` of SQLite metadata (`db.sqlite` + `db.sqlite-wal`) and 1,556 data files. Production holds `4.2 GiB` of SQLite metadata (`db.sqlite` 3.13 GiB + `db.sqlite-wal` 1.00 GiB) and 35,498 data files. Disposable runs therefore do not reproduce production's SQLite B-tree/WAL working-set thrashing; however, because 4.2 GiB is 8–16× larger than 256–512 MiB, none of the three tested ceilings can cache production's full SQLite file either.
2. **Concurrent host load:** The experiment ran on the live Nalgrove host while sibling Pass 38 tasks ran Rust builds and PostgreSQL tests (`load1` 9.4–16.7), causing shared NVMe I/O variance and host-wide `kswapd` page scans across trials. Latin-square ordering balanced position bias across the three limits, and per-trial ranges are reported alongside medians.
3. **Loopback S3 without TLS proxy or `checklist-transfer-edge`:** Clients spoke HTTP SigV4 directly to Garage on `127.0.0.1:55440`, omitting `checklist-garage-tls-1` (Caddy TLS), `checklist-transfer-edge`, and Tailscale network latency. Real Checklist transfers have higher network/proxy overhead, which further reduces the user-visible benefit of loopback page-cache speedups.
4. **Zero-swap disposable containers vs implicit production swap:** Disposable containers enforced `--memory-swap` equal to `--memory` (0 swap), whereas production `compose.yml` omits `memswap_limit` and gives Garage 256 MiB of swap.
5. **Scaled-down backup sizes:** Backup tests used 128 MiB objects (near production's 139.7 MB / 133.2 MiB median) rather than production's p95–max 1.95–2.15 GB (1.82–2.00 GiB) bundles; larger objects stream even more cleanly past all three ceilings and would show even less sensitivity to 256 vs 512 MiB.
6. **Short phase durations:** Individual active phases ran for `0.8–10.6 s` wall time (`attach_download` `0.78–1.30 s`, `attach_upload` `1.79–5.79 s`, `backup_read` `1.66–3.70 s`, `backup_write` `3.52–10.64 s`, `mixed` `2.72–7.59 s`), giving only `1–11` 1-second cgroup/host telemetry samples per phase and contributing to the wide per-trial throughput ranges (operation sample counts per phase are fixed and reported in the results table).
7. **Pilot pass and interrupted Trial 2 attempt:** Before the aggregated 3-trial dataset, one pilot pass (`256m -> 384m -> 512m`) ran and the first `--trials 3` invocation hit the MCP client 3-minute timeout during Trial 2 `512m` (its disposable container `checklist-p38-cl718-garage-512m` was removed and the interrupted Trial 2 scratch directories were moved aside). Trials 2 and 3 then ran as separate `--trial-only 2` and `--trial-only 3` invocations and were combined via `--aggregate --trials 3` into `results-all.json` (documented in `/evidence/nalgrove/2026-12-19-nalgrove-cl-718-garage-bench.md`).

## Evidence and reproducibility

All benchmark harness code, raw per-trial JSON outputs, and the host root action log live outside git:

- Harness: `/evidence/checklist/2026-12-19-nalgrove-cl-718/bench_garage_memory.py` (`sha256: ea333e54f1496257e12b20c4fe5d4ae87290fb3b588d7aeacedab09d2a2188ea`)
- Aggregated 3-trial dataset: `/evidence/checklist/2026-12-19-nalgrove-cl-718/results-all.json` (`sha256: 71d7e4daca7797dccb1ffb89c9429c64b035f588f1ff167c0d1b229a293759fd`)
- Per-limit rollups:
  - `/evidence/checklist/2026-12-19-nalgrove-cl-718/result-256m.json` (`sha256: 3c3b4a4954cc3b020cd895fa96a5e8bf1b10488bce5d0a5e64383a8a1e980726`)
  - `/evidence/checklist/2026-12-19-nalgrove-cl-718/result-384m.json` (`sha256: 5ada1892ca49c120b921050fe9957c56bf10d5487d02f9749ae50a54cc288ecf`)
  - `/evidence/checklist/2026-12-19-nalgrove-cl-718/result-512m.json` (`sha256: 0e03a85a4fb302800e37fb51bc64d8aa2aecfbe4ac41fb3b3f53245e22bfb296`)
- Host root action and cleanup log: `/evidence/nalgrove/2026-12-19-nalgrove-cl-718-garage-bench.md` (`sha256: b4f5b3371f245dd0b8feb3b1cc54c2f4609800f7c0791868264f592f96640f84`)
