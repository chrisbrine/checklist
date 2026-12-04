# Checklist server: plan and status

Owner direction, 1 December 2026 (chat with the orchestrating Claude session in the Checklist
folder). This plan replaces the server-mode passes 13 to 19 (CL-T136 to CL-T143) and item 1 of
pinned decision `2f621029` ("local mode stays the default").

1. The server is separate from the app. It runs on a network host or wherever the owner sets it
   up. The macOS app becomes a client (a front-end view) of a server URL.
2. The server uses caching and keeps data out of process memory.
3. The server database is PostgreSQL.
4. Files use a private object store with the S3 API. Files are easy to update per project and
   ticket, and the server knows exactly what to clear when a ticket closes.
5. The server is written in Rust, so it is fast, small in memory and easy to compile for other
   systems.
6. One monorepo holds the app, the server and the clients.
7. The primary repository is `chris/checklist` on Nalgrove Gitea
   (`https://git.nalgrove.home.arpa/chris/checklist.git`). `github.com/chrisbrine/checklist` is a
   read-only mirror, pushed by the Nalgrove `fleet-git-mirror` timer every 5 minutes.
8. All implementation and review runs on Codex Sol 6.2 with an effort per task. This work uses
   this plan document, not Checklist tickets.
9. Owner direction, 1 December 2026 (later the same day): the app gets the Agents section, is
   pre-set up for the server, and is reduced to what the owner needs: mostly watching tickets,
   plus what the owner must verify (Needs You answers, approvals and owner reviews) and notes.
   Agents make all other changes through MCP. Phase 0c defines this (`docs/server/ui.md`).
10. Owner direction, 1 December 2026: the server is built modularly. Each build and test run
    compiles and tests only the crates a change affects, so builds and tests stay fast. Package
    2E supplies the tools; every brief follows the rule.
11. Owner direction, 1 December 2026: the Agents section shows what each agent receives, grouped
    by ticket; a ticket's thread closes when the ticket is Done; the owner can send a message to
    an agent there, and other agents can send through MCP. Phase 0d amends the contracts.
12. Owner direction, 1 December 2026: all of this stays easy and minimal in how it is done. The
    client works with T3 Code without changes to T3 Code, through T3's own CLI (`t3 thread
    start|send|show|list --json`, `t3 app`) and the shared agent MCP configuration; where T3 offers
    no route, agents use Checklist through MCP. Phase 0e defines this.
13. Owner decisions, 2 December 2026: (a) Checklist may stay offline for as long as the cutover needs; no
    other app uses it. (b) The orchestrator decides which agents connect (all of the owner's agents: Nalgrove
    agent containers, T3 Code, Mac Claude Desktop and Codex), after tests with synthetic data. (c) Backups
    follow the NAS setup and stay small: a setting `backup_keep_count` (default 2) keeps that many verified
    backups and removes older ones; the newest verified backup is never removed. Checklist writes its
    backups (PostgreSQL dump plus object copy) to the HDD pool (`/mnt/pool/backups/checklist`, separate
    drives from the SSD that holds the live data); Backrest's nightly `/srv/appdata` snapshot covers the
    configuration; no continuous WAL archive and no off-box copy. Package 3Hb-2 applies this.
14. Owner approval, 2 December 2026: package 8A may add the Checklist stack (PostgreSQL, Garage, the private
    Caddy route and the backup mount on the HDD pool) to the Fleet repository and deploy it on Nalgrove.
15. Backup confidentiality (owner asked for the best design, 2 December 2026): every Checklist backup is encrypted at rest in the
    `age` format with an X25519 key that only the recovery worker can read (stack secret, mode 0600; Backrest's encrypted `/srv/appdata`
    run keeps a recoverable copy). This matches the NAS convention (restic and kopia repositories are encrypted). The Homepage (family and
    guests) and Beszel containers, which bind `/mnt/pool` read-only for disk usage, get a masking mount over the Checklist backup path. The
    8A gate checks that no other container reaches the path and that the backup root holds no plaintext. A backup is verified after
    encryption by decrypting it and checking its digests. Manual recovery works with the stock `age -d` tool.
16. T3 Code (orchestrator decision under the owner's direction "if not and it just depends on the agents themselves its ok", 2 December
    2026): agents in T3 Code use Checklist through the shared MCP configuration and the 6A broker, with no change to T3. **Start in T3** is off
    in this release: T3's stock CLI sends the first prompt before it returns a thread ID, so the server cannot prove the T3-to-provider
    conversation mapping before that prompt. The server refuses the start with `T3_START_UNAVAILABLE`; the app hides the action. **Open in
    T3** is also off in this release: no production path records a verified self-attachment link for a T3 thread, so the owner read reports
    no link and the app hides that action too.
17. Native conversation proof (owner, 3 December 2026, about 6:50 PM PDT).
    “for proof honestly it should accept messages from the server, and you can find a way to work with proving it work with tests. But basically can point to the server its on (if we know) and info on where its at.”
    “Read what I stated and decide what to do with going forward”
    Qualify a server-issued proof message against the exact native conversation
    and its isolated MCP reply. Show the proof method and verified location when
    available. An independently verified launch can use app-level MCP pickup.
    The owner also authorized short real test conversations using the signed-in
    Codex and Claude Code CLIs on Nalgrove (3 December 2026, about 6:55 PM PDT).
    [Auth contract](auth.md#machines-and-sessions) · [Qualification runs](work-breakdown.md#conversation-proof-fix-runs)

## Facts this plan uses (measured 1 December 2026)

- Nalgrove: Minisforum N5 Max, Ryzen AI Max+ 395 (32 threads), 64 GB unified memory (35 GiB free),
  Ubuntu 26.04.1, x86_64, systemd 259, Docker Compose stacks behind Caddy and Authelia, Tailscale
  subnet route and split DNS (`*.nalgrove.home.arpa` at home and away). SSD: 5 NVMe in RAID 0
  (`/srv/appdata`, `/srv/ai`). HDD: 37 TB RAID 0 pool (`/mnt/pool`). Agent containers can reach
  only Caddy on 443 and SSH on the Mac. Details: `~/Documents/Work/Fleet/docs/`.
- Current store: `checklist.sqlite` 3.3 GB. About 70 % is operation logs: `storage_job` records
  (1,392 MB, rows up to 4.9 MB) and saved command results (1,025 MB, rows up to 2.6 MB). Ticket
  data is under 100 MB. Objects 5.4 GB in 4,060 files; backups 79 GB; `staging` 9.2 GB of old
  pre-upgrade copies.
- Current service memory: footprint 2,206 MB, peak 4,341 MB, live allocations 212.5 MB, heap
  fragmentation 1.9 GB. SQLite page cache 21 MB.
- The macOS app has no `import GRDB`. It calls the service with `store.request(...)` over a Unix
  socket (`ChecklistIPC`). ChecklistCore has 220 files; 179 import GRDB; about 960 SQL lines.
- MinIO Community Edition was archived in February 2026. It is not an option.

## Target design

| Part | Language | Where |
|---|---|---|
| `checklist-server`: HTTPS API, event stream, MCP (Streamable HTTP), domain rules, workers | Rust | Any Linux or macOS host |
| PostgreSQL (current stable major) | | Next to the server |
| Object store with the S3 API: Garage 2.6 (phase 1 result, `object-store-comparison.md`); the server uses only basic S3 calls, so SeaweedFS or RustFS can replace it | | Next to the server |
| `checklist` CLI: commands, stdio MCP shim, machine host (note delivery, session report) | Rust | Every computer and agent container |
| macOS app (front end only) | Swift | Any Mac |

## Monorepo layout

The Swift package stays at the repository root (`Package.swift`, `Sources/`, `Tests/`) until the
cutover, so the current builds, scripts and fixed build workspaces keep working
(`docs/monorepo-workspace.md`). New parts go in new top-level folders:

```
server/                    Cargo workspace (rust-toolchain.toml pins the toolchain)
  crates/checklist-domain      domain rules and types, no I/O
  crates/checklist-store       PostgreSQL repositories and migrations
  crates/checklist-objects     object service (S3 API, presigned URLs, versions, retention)
  crates/checklist-api         HTTP routes, event stream, MCP routes, authentication
  crates/checklist-server      binary: configuration, wiring, health, metrics, workers
  crates/checklist-client      shared client library (used by the CLI and the tests)
  crates/checklist-cli         binary `checklist`: CLI, stdio MCP shim, machine host
  crates/checklist-difftest    differential tests against the current Swift service
deploy/local/              Compose bundle for one computer (server, PostgreSQL, object store)
deploy/nalgrove/           source of the Fleet stack `stacks/checklist`
docs/server/               contracts and this plan
```

After the cutover, the Swift app moves to `apps/macos/` in one change with its scripts.

Initial Rust stack (phase 0 confirms or changes each item with a reason): tokio, axum, sqlx
(PostgreSQL, compile-time checked queries), the `object_store` crate or `aws-sdk-s3` for S3
(presigned URLs required), `rmcp` for MCP, serde, tracing, jemalloc on Linux. Linux binaries are
static (musl) for x86_64 and aarch64.

## Caching rules

1. PostgreSQL buffers and the OS page cache hold the data. The server process holds no tables.
2. One in-process cache of decoded hot records, keyed by ID and revision, with a byte limit.
   PostgreSQL `LISTEN/NOTIFY` removes changed entries.
3. HTTP resources carry an ETag equal to their revision (`304 Not Modified`).
4. File bytes move through presigned URLs, not through the server process.
5. Streams for large reads. A maximum stored row size.
6. Memory targets (to measure): server steady below 256 MiB, peak below 768 MiB.

## Object rules

- Key: `projects/<project>/tickets/<ticket>/<kind>/<object>/v<revision>/<name>`, with
  `projects/<project>/shared/...`, `trash/<date>/...` and `system/backups/...`.
- The `objects` table in PostgreSQL is the index: owner project and ticket, key, size, SHA-256,
  kind, state, `retain_until`, hold flag.
- An edit uploads a new version. The application keeps the versions.
- At Done or cancel, objects get `retain_until = closed_at + closed_days`. Cleanup moves the
  ticket prefix to `trash/`; a lifecycle rule expires `trash/`. Each project can list what will
  be cleared, with sizes and dates.

## Phases

Effort rule: xhigh for contracts, owner authentication, write concurrency and idempotency, the
move and the security review; high for implementation against a fixed contract, reviews before
merge and release checks; medium for comparisons, deployment files, docs and tools.

| # | Phase | Sol effort | Gate | Status |
|---|---|---|---|---|
| 0a | Contracts: architecture, API, event stream, MCP over HTTP, authentication, PostgreSQL schema, data mapping from every SQLite record type, objects, cache, move format, differential tests, work breakdown | xhigh | Two new Sol reviewers find no blocking issue | done 1 Dec after 3 fix rounds (reviews `review-0a-*.md`); 3 move-transform and 2 should-fix items carried to packages 7Aa/7Ab/2B/4B (`work-breakdown.md`) |
| 0b | Rust workspace and local Compose bundle (PostgreSQL + Garage) | medium | `cargo build`, `cargo test`, `cargo clippy` pass; Compose bundle starts and passes its health checks | done 1 Dec after 2 fix rounds (reviews `review-0b*.md`); server image 31 MB, 9.6 MiB idle; open should-fix for phase 2: reject Garage-incompatible bucket aliases before provisioning |
| 0c | Minimal client UI, Agents section and client pre-setup (`ui.md`, client packages) | high | Independent Sol review passes | done 1 Dec after 1 fix round (`ui.md`); one Draft-publication item carried to package 5E |
| 2E | Modular build and test tools: affected-crate selection, fast dev profile and linker, one test binary per area, cached Docker dependency layer, measured times | high | Measured: a one-crate change rebuilds and tests only that crate and its dependents; times recorded | done 1 Dec after 1 fix round: `scripts/affected.sh` selects changed crates, dependents and gates; one-line edits rebuild in 0.3-2.6 s; Docker dependency layer cached |
| 0d | Agents section: received messages per agent, close on Done, owner and agent send | high | Independent Sol review passes | done 1 Dec (reviewed with 0e) |
| 0e | Minimal pass on the Agents and client contracts; T3 Code integration through its CLI | high | Independent Sol review passes | done 1 Dec after 1 fix round; T3 start/open through its CLI, notes by MCP pickup until T3 can report pending items; simplification decisions in `work-breakdown.md` |
| 3Hb-2 | Backup retention by count (`backup_keep_count`, default 2) in place of generation retention; backup location on the HDD pool; no WAL archive | high | Independent Sol review passes | queued 3 Dec (after 4B) |
| 1 | Object store comparison and PostgreSQL sizing on Nalgrove (disposable) | medium | Measured memory, throughput, prefix delete, presigned URLs | done 1 Dec: Garage 2.6.0 chosen (peak 117 MiB, 10,000-key delete 1.3 s); the local bundle moves from SeaweedFS to Garage in phase 2 |
| 2 | Server base: configuration, HTTP, health, metrics, migrations runner, S3 client | high | Health check on Linux and macOS | phase 2 done 1 Dec: 2A, 2B, 2C, 2D (differential runner with in-process Swift reference), 2E, 2F |
| 3 | Domain and storage, one domain group per package | xhigh / high | Differential tests equal to the Swift service | done: 3A0, 3A, 3B, 3Ga, 3Gb, 3C, 3D, 3E, 3F, 3Ha, 3Hb, 3Hc (project transfer); in progress: 3Gc; open: follow-up 3Ha-2, 3I |
| 4 | Object service | high | Clear list equals the removed objects | 4A done 2 Dec; 4B (cleanup schedules, Trash, backup capture and proof, portable export) done 3 Dec |
| 5 | Clients: Rust CLI and MCP shim, machine host; Swift app HTTPS client, server URL and pairing, owner device key | high / xhigh | App works against a remote server with no local files | 5A done 1 Dec; 5B (Rust client, CLI, stdio MCP shim, machine host, Mac templates) done 2 Dec |
| 6 | Agents section; identity for container agents and T3 Code | high / xhigh | A Nalgrove agent claims and submits a synthetic ticket | |
| 7 | Move tool: SQLite export, PostgreSQL and object import, counts and hashes; rehearsal on an owned copy | xhigh | Full rehearsal with a measured offline window | |
| 8 | Nalgrove deployment (Fleet stack, Caddy site, Kuma, backups, pinned tags) | medium | Allowed and refused access; one real operation | |
| 9 | Security review and release check | xhigh / high | No blocking findings | |
| 10 | Cutover; the old store stays read-only on the Mac for rollback | high | First answered call; agents reconnect | |

## Orchestration rules

- The orchestrating session briefs Sol runs with `.local/orchestrator-scripts/run_sol.sh` in the
  background, reviews results, commits to `main` and pushes to `origin` (Gitea).
- Sol runs write only the paths in their brief and never commit, push, branch or create
  worktrees. No permanent deletes: move files to `~/.Trash`.
- Each package gets a review by a new Sol session that did no work on it, before merge.
- At most 2 heavy Sol jobs at once: one Codex account serves this work and the Nalgrove agents.
- The current Swift service and its store stay untouched until phase 10.
