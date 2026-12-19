# Object stores and PostgreSQL on Nalgrove

Measured 1 December 2026 on Nalgrove, Linux amd64 with Docker 29.10.1. All write workloads used disposable data on the SSD scratch filesystem at /srv/scratch/checklist-bakeoff. The server plan leaves the production object-data filesystem open, so there was no HDD run.

## Recommendation

Use **Garage 2.6.0** as the first Nalgrove deployment candidate. It passed private SigV4 access,
presigned transfer and expiry, prefix lifecycle enforcement, restart and byte backup. It used
116.7 MiB at sampled load peak, deleted 10,000 keys in 1.272 s, and had the fastest 200 MiB PUT
at 683 MiB/s. This fits the current design, where PostgreSQL holds the object index and the
application uses revisioned keys. Keep ownership, holds and retention dates in that index.

Garage has no S3 object tagging and its 200 MiB GET rate was the lowest of the three. Use
SeaweedFS if S3 tags become a requirement. It also led the 1 MiB PUT and 1 KiB GET cases.
RustFS gave the fastest 200 MiB GET and supported tags, with a 25.569 s prefix deletion
in this run. Garage's daily lifecycle worker means a production check should measure
the lag for a normal relative-age rule. For post-deployment Garage memory-limit sizing
(256 vs 384 vs 512 MiB under attachment and backup workloads), see
[Garage 2.6.0 memory sizing on Nalgrove](garage-memory-sizing.md).

## Versions

Source and license pages checked 1 December 2026. Image size is Docker's local image size in bytes. Images were pulled by explicit version tag and the runs recorded their repository digests.

| Product | Version | Released | License | Image | Image bytes |
| --- | --- | --- | --- | --- | ---: |
| SeaweedFS | 4.56 | 30 Nov 2026 | Apache-2.0 | chrislusf/seaweedfs:4.56 | 1,118,416,593 |
| RustFS | 1.0.7 | 26 Nov 2026 | Apache-2.0 | rustfs/rustfs:1.0.7 | 500,963,312 |
| Garage | 2.6.0 | 24 Nov 2026 | AGPL-3.0 | dxflrs/garage:v2.6.0 | 98,954,077 |
| PostgreSQL | 19.0 | 19 Nov 2026 | PostgreSQL License | postgres:19.0 | 674,354,440 |

- SeaweedFS. [Release](https://github.com/seaweedfs/seaweedfs/releases/tag/4.56) · [License](https://github.com/seaweedfs/seaweedfs/blob/4.56/LICENSE)
- RustFS. [Release](https://github.com/rustfs/rustfs/releases/tag/1.0.7) · [License](https://github.com/rustfs/rustfs/blob/1.0.7/LICENSE)
- Garage. [Official release index](https://garagehq.deuxfleurs.fr/_releases.html) · [License](https://github.com/deuxfleurs-org/garage/blob/v2.6.0/LICENSE)
- PostgreSQL. [Release](https://www.postgresql.org/docs/release/19.0/) · [License](https://www.postgresql.org/about/licence/) · [Docker image source](https://github.com/docker-library/official-images/blob/master/library/postgres)

MinIO was excluded per the server plan.

## Measurement method

Each S3 candidate ran alone on the same published IPv4 loopback endpoint. The same host-side
Python client used botocore 1.40.72, SigV4, path-style S3 calls, and eight workers. The five-object
case used five workers. Each PUT used one request, including for the 200 MiB objects. Each GET
consumed the response and checked SHA-256. Raw HTTP requests to presigned URLs used Requests
2.32.5 and sent no SDK authorization headers. An unsigned HEAD checked that the test object
was private.

The client reused the same random-byte fixtures across candidates. PUT latency includes reading
the local fixture and sending the request. GET latency includes reading and hashing the body.
Throughput divides payload bytes by whole-batch wall time. p50 is the median and p95 uses the
nearest rank, so p95 is the slowest of five requests in the large case. GET followed PUT with no
cache flush. These are loopback measurements with warm reads, and client work is included.

Idle memory is the median of three samples after 12 seconds of settling. Load memory is the largest
sample during the transfer and prefix cases. Docker's Linux CLI subtracts inactive file cache from
the displayed memory. The sampling interval can miss brief peaks. The load starts with an empty
S3 bucket, and there was no attempt to quiesce other workloads on the host. [Docker stats reference](https://docs.docker.com/reference/cli/docker/container/stats/)

LIST timing includes all pages. The prefix test checked the exact 10,000 keys and used ten
DeleteObjects calls of up to 1,000 keys. Delete timing covers only those calls. The client checked
every deletion acknowledgment, verified the prefix was empty, and read the adjacent control.


## S3 results

Each cell contains throughput in MiB/s, then p50 and p95 in milliseconds.

| Workload | Direction | SeaweedFS | RustFS | Garage |
| --- | --- | ---: | ---: | ---: |
| 1 KiB × 2,000 | PUT | 0.696 / 8.066 / 15.001 | 0.466 / 16.491 / 24.617 | 0.755 / 10.231 / 14.492 |
| 1 KiB × 2,000 | GET | 1.055 / 4.865 / 19.281 | 0.828 / 5.431 / 26.642 | 0.970 / 4.298 / 22.666 |
| 1 MiB × 500 | PUT | 489.667 / 15.731 / 21.815 | 176.976 / 34.085 / 47.319 | 448.247 / 17.597 / 23.036 |
| 1 MiB × 500 | GET | 1,042.841 / 6.973 / 13.040 | 769.861 / 9.717 / 16.669 | 1,109.692 / 6.657 / 11.137 |
| 200 MiB × 5 | PUT | 289.479 / 3,426.246 / 3,453.448 | 623.188 / 1,588.182 / 1,603.927 | 683.172 / 1,437.489 / 1,463.451 |
| 200 MiB × 5 | GET | 5,918.613 / 165.191 / 165.879 | 6,479.636 / 149.051 / 151.528 | 2,726.070 / 362.472 / 365.360 |

| Check | SeaweedFS | RustFS | Garage |
| --- | ---: | ---: | ---: |
| Idle memory median | 48.01 MiB | 249.9 MiB | 59.92 MiB |
| Sampled load peak | 1.317 GiB, 13 samples | 412.5 MiB, 30 samples | 116.7 MiB, 11 samples |
| LIST 10,000 keys | 0.404 s, exact | 0.579 s, exact | 0.419 s, exact |
| Delete 10,000 keys | 3.080 s, exact | 25.569 s, exact | 1.272 s, exact |
| Presigned PUT and GET | HTTP 200, exact bytes | HTTP 200, exact bytes | HTTP 200, exact bytes |
| Both URLs after 5 s expiry | HTTP 403 at 7 s | HTTP 403 at 7 s | HTTP 400 at 7 s |
| Unsigned HEAD of private object | HTTP 403 | HTTP 403 | HTTP 403 |
| User metadata | Exact round trip | Exact round trip | Exact round trip |
| Object tags | Exact round trip | Exact round trip | HTTP 501 NotImplemented |
| Restart | Six SHA-256 matches | Six SHA-256 matches | Six SHA-256 matches |
| Backup of 2,000 × 1 KiB | 2.862 s, verified | 2.583 s, verified | 2.163 s, verified |

The presigned key included a space, a plus sign and a Unicode character. Each expired PUT left
the original bytes intact. Restart verification checked the first and last object in each size
class. The Docker restart was a controlled stop and start. The large transfer numbers include
loopback and page-cache effects. Garage's missing object tags match its pinned release's S3
compatibility table. [Garage S3 compatibility, checked 1 Dec 2026](https://github.com/deuxfleurs-org/garage/blob/v2.6.0/doc/book/reference-manual/s3-compatibility.md)

## Prefix lifecycle

All three accepted and returned an enabled Days=1 rule with a trash/ prefix filter. RustFS
also reported an expiry header on the matching object's HEAD. The test then installed an
absolute date already in the past and checked whether the matching object disappeared while
trash-control/probe remained readable. This checked enforcement within the run. The one-day
rule was too long to watch age out.

| Product | Result for the past-date rule |
| --- | --- |
| SeaweedFS | The bounded manual lifecycle shard pass exited 0. The next HEAD returned 404 and the control matched its original SHA-256. |
| RustFS | The probe survived the roughly 65-second default observation. The reopened store used a 10-second scanner cycle and 1-second start delay. HEAD returned 404, LIST found no matching keys, and the control matched. |
| Garage | The probe survived the roughly 65-second default observation. A reopen with an explicit container-local next-day timezone advanced the lifecycle worker's completed date. HEAD returned 404, LIST found no matching keys, and the control matched. The timezone setting applied only inside the Garage test container. |

These checks establish prefix matching and logical expiration. Disk reclamation and the
production delay from eligibility to deletion were outside the measurement.
Lifecycle references checked 1 December 2026. [SeaweedFS lifecycle operator guide](https://github.com/seaweedfs/seaweedfs/wiki/S3-Lifecycle-Operator-Guide) · [RustFS 1.0.7 scanner controls](https://github.com/rustfs/rustfs/blob/1.0.7/docs/operations/scanner-runtime-controls.md) · [Garage 2.6.0 worker](https://github.com/deuxfleurs-org/garage/blob/v2.6.0/src/model/s3/lifecycle_worker.rs)

## Operations and backup

| Product | Benchmark configuration | Admin and browsing path |
| --- | --- | --- |
| SeaweedFS | One mini process, one data bind, CLI flags and two public fixture environment values. No hand-written configuration file. | Built-in Admin UI and filer browser. SeaweedFS documents WebDAV as another path. Admin and WebDAV ports stayed unpublished for this run. |
| RustFS | One data bind, two runtime flags and built-in throwaway test values. No hand-written configuration file. | The built-in Console manages and browses buckets. Its published loopback root returned HTTP 403 to the test client. A signed S3 browser or read-only rclone mount is another path. |
| Garage | 306-byte TOML file and one data bind. The CLI assigned and applied a single-node layout, then created the bucket, imported the test key and granted it access. | The CLI covers normal administration. Garage 2.6.0 includes a web admin GUI that stayed unpublished. For private object browsing, use a signed S3 client or read-only rclone mount. |

Operation references, checked 1 December 2026. [SeaweedFS Admin UI](https://github.com/seaweedfs/seaweedfs/wiki/Admin-UI) · [SeaweedFS WebDAV](https://github.com/seaweedfs/seaweedfs/wiki/WebDAV) · [RustFS Console](https://docs.rustfs.com/en/administration/console) · [Garage deployment and web admin](https://github.com/deuxfleurs-org/garage/blob/main-v2/doc/book/cookbook/real-world.md) · [rclone mount](https://rclone.org/commands/rclone_mount/)

For a byte backup, use a read-only S3 remote and run **rclone copy remote:bucket /path/to/new-copy**.
Copy the whole bucket into a new directory with the keys as relative paths. Verify the copied
file count, sizes and SHA-256 values against a manifest consistent with the PostgreSQL objects
index. This run timed the same LIST-and-GET method with the benchmark client, for the 2,000
small objects only. It verified source bytes during the copy and all saved bytes on reread.
This is a byte copy. A restorable Checklist backup also needs a consistent PostgreSQL snapshot
and its object manifest. The scratch copy does not protect against loss of the host or SSD.
rclone references checked 1 December 2026. [S3 configuration](https://rclone.org/s3/) · [copy command](https://rclone.org/commands/rclone_copy/)

## PostgreSQL idle baseline

Each configuration ran for 10 minutes on a fresh, empty PostgreSQL 19.0 cluster. A
readiness check and a single settings query preceded the run. There were 11 Docker
memory samples at 60-second intervals, including minute 0 and minute 10.

| Configuration | shared_buffers | effective_cache_size | work_mem | max_connections | Idle median | Min–max | Minute 10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Default | 128 MB | 4 GB | 4 MB | 100 | 31.87 MiB | 31.33–64.56 MiB | 31.71 MiB |
| Proposed Nalgrove | 1 GB | 8 GB | 16 MB | 50 | 55.57 MiB | 55.12–94.13 MiB | 55.40 MiB |

The proposed settings added 23.70 MiB to the observed idle median. A populated buffer cache
and concurrent query operations can use more memory. The effective_cache_size setting is a
planner estimate. PostgreSQL references checked 1 December 2026. [Memory settings](https://www.postgresql.org/docs/19/runtime-config-resource.html#RUNTIME-CONFIG-RESOURCE-MEMORY) · [Planner cost settings](https://www.postgresql.org/docs/19/runtime-config-query.html#RUNTIME-CONFIG-QUERY-CONSTANTS)
