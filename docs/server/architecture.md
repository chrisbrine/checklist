# Checklist server architecture

The [server plan](plan.md) sets the boundaries. A server installation is single-owner. One
installation may contain many projects. PostgreSQL owns domain state. The private S3 store
holds immutable bytes. The Mac app and agent machines connect to the configured HTTPS origin.
A local deployment uses these same protocols. A connection failure never creates a local
store or routes the action to a different server.

## Workspace and crate boundaries

<!-- quality-crate-map -->
| Crate | Owns | Internal dependencies |
|---|---|---|
| checklist-council | Fleet v1 interchange validation, round transitions and report bindings. No model selection or I/O. |  |
| checklist-domain | Command and wire types, validators, state transitions, authorization facts and error codes. Pure decisions over supplied facts. | checklist-wire |
| checklist-container-folder | The folder of a container conversation: its coordinates, the lasting facts and key that recognise it after a recreated container or a restart, and the server's answer about it (CL-586, CL-1027). | checklist-domain |
| checklist-integration-activity | External activity change detection, bounded 16 KiB untrusted-content note composition, snapshot refresh coordination and ordinary handler/orchestrator note delivery for linked open tickets (CL-750). | checklist-domain, checklist-integration-core, checklist-store-core, checklist-store-events, checklist-store-integrations, checklist-store-projects, checklist-store-routing, dev:checklist-store-communication-service, dev:checklist-store-identity, dev:checklist-test-pg |
| checklist-integration-core | Provider-neutral external issue integration framework: IssueSource trait, versioned registry, normalized models, mapping/text helpers, shared `ProviderHttp` client/retry/rate-limit helpers, FakeIssueSource and reusable conformance suite. Zero SQL. |  |
| checklist-integration-bridge | Typed private integration messages, device authorization progress, sanitized error mappings, integration edge/work Prometheus metrics, private file helpers, and CLI `--token-stdin` staging client (`CL-751`, `CL-1004`, `CL-1020`). | checklist-domain, checklist-integration-core |
| checklist-integration-edge | Separate integration-edge process holding external credentials (mode-0600 `integration_key_file` AEAD, OAuth device grants, single-use handle staging, in-memory Fleet vault resolution), authenticated private server↔edge bridge and typed client, host allowlists, post-DNS/redirect SSRF guard, dual CA split, rate-limit scheduling and bounded managed attachment streaming. | checklist-domain, checklist-integration-bridge, checklist-integration-core, checklist-integration-gitea, checklist-integration-github, checklist-integration-sentry, checklist-object-operations |
| checklist-integration-gitea | Gitea REST API v1 adapter implementing IssueSource, configurable Fleet Gitea host support, type=issues intake with assets/timeline, marker-idempotent actions and X-Gitea-Signature HMAC-SHA256 webhook nudge verification. | checklist-integration-core |
| checklist-integration-github | GitHub REST API v2022-11-28 adapter implementing `IssueSource`, GitHub App manifest/JWT installation-token minting, fine-grained PAT fallback, ETag conditional paging, PR exclusion, attachments, issue-form/label mapping and marker-idempotent actions (CL-752). | checklist-integration-core |
| checklist-integration-intake | Provider-neutral external item intake service: Draft ticket assembly, `external-snapshot.json` and bounded attachment staging, cross-source reference linking, per-run cap carry-over, start-mode filtering, read-only dry-run preview and single-transaction atomic commits (CL-748). | checklist-domain, checklist-integration-core, checklist-integration-edge, checklist-store-core, checklist-store-events, checklist-store-integrations, checklist-store-projects, dev:checklist-store-tickets, dev:checklist-test-pg |
| checklist-integration-runner | Automatic global check scheduler (`service:integration-check`), on-demand check admission/join-in-flight, sequential check runner with write-admission cooperation, account-vs-link fault isolation, pluggable item handoff processor and `diagnostics_summary.integrations` projection (CL-747). | checklist-integration-activity, checklist-integration-core, checklist-integration-edge, checklist-integration-intake, checklist-store-core, checklist-store-events, checklist-store-integrations, dev:checklist-test-pg |
| checklist-integration-sentry | Sentry (sentry.io) API v0 adapter implementing IssueSource, regional API host discovery, unresolved-issue intake, latest/recommended events and stack frames, attachments, regression reporting and resolve modes. | checklist-integration-core |
| checklist-integration-writeback | Provider-neutral external issue write-back outbox planner, public-safe `external_note` validator/comment builder, durable outbox delivery worker and ticket receipt/ref projector (CL-749). | checklist-integration-core, checklist-integration-edge, checklist-store-core, checklist-store-integrations, checklist-store-projects, checklist-store-review, dev:checklist-test-pg |
| checklist-store-activity | Authenticated activity cursors, projections and transaction-local health types. | checklist-domain, checklist-store-core |
| checklist-store-activity-service | Authenticated activity and health reads, history, event streaming and retirement routes. | checklist-domain, checklist-store-activity, checklist-store-admission, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-projects |
| checklist-store-admission | Command admission, receipts and their removal-fence and storage-job projections (CL-787), durable operation execution and worker lease transactions. | checklist-domain, checklist-store-core, checklist-store-events |
| checklist-store-agent-service | Scoped agent roster, received evidence and T3 binding projections. | checklist-domain, checklist-store-core, checklist-store-projects, checklist-store-routing |
| checklist-store-authority | Work claims, attempts, file reservations, takeover and closure persistence. | checklist-council, checklist-domain, checklist-store-admission, checklist-store-claim-stale, checklist-store-core, checklist-store-events, checklist-store-projects, checklist-store-review, checklist-store-tickets, checklist-store-triage |
| checklist-store-claim-stale | Cause-differentiated `STALE_CLAIM` classification and claim closure helpers (CL-839). | checklist-store-core, checklist-store-projects |
| checklist-store-backup-records | Protected backup generations, publication, attention, pruning, validation and restore records. | checklist-domain, checklist-object-recovery, checklist-store-admission, checklist-store-core, checklist-store-events |
| checklist-store-communication | Protected message transactions, content, mentions and delivery projections. | checklist-domain, checklist-store-admission, checklist-store-core, checklist-store-events, checklist-store-projects, checklist-store-routing |
| checklist-store-communication-service | Scoped communication, inbox reads, Human Requests and signed reply composition. | checklist-domain, checklist-store-admission, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-owner, checklist-store-projects, checklist-store-routing, dev:checklist-store-migrations |
| checklist-store-core | Verified primary, database transaction fences, bounded cache, migration runner, authenticated page cursors, durable job enqueueing, shared routing/payload/event primitives, integration hooks and store errors. | checklist-domain |
| checklist-store-events | Transactional event allocation, audit writes and wake publication. | checklist-store-core |
| checklist-store-identity | Credentials, signed owner admission and proof issuance, enrollment, recovery and broker records. | checklist-domain, checklist-store-admission, checklist-store-core |
| checklist-store-identity-service | Authenticated receipt recovery, compatibility writes, broker setup, owner connection access, desktop observations, native handoff and workflow preparation. | checklist-domain, checklist-object-operations, checklist-object-recovery, checklist-store-admission, checklist-store-authority, checklist-store-communication-service, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-identity-access, checklist-store-media-decisions, checklist-store-native, checklist-store-native-service, checklist-store-project-service, checklist-store-projects, checklist-store-review-batches, checklist-store-review-mutations, checklist-store-tickets |
| checklist-store-integrations | Forward PostgreSQL 19 store layer for external issue integration connections, links, retrieved items, write-back outbox actions, check runs, observer bindings, and additive installation schedule settings over a dedicated bounded integration pool. | checklist-domain, checklist-integration-core, checklist-store-core, checklist-store-events, checklist-store-projects, checklist-store-tickets, checklist-store-triage, dev:checklist-object-recovery, dev:checklist-store-admission, dev:checklist-store-project-transfer, dev:checklist-store-retention, dev:checklist-test-pg |
| checklist-store-media-authoring | Media authoring records, canonical shape and project-scoped media reads. | checklist-domain, checklist-store-admission, checklist-store-core, checklist-store-media-schema, checklist-store-projects |
| checklist-store-media-schema | Pure media review type schema validation, material definition encoding and starter definitions (extracted from `checklist-store-media-authoring`). | checklist-domain |
| checklist-store-media-browser | Batched browser and owner-web Media review read projections. | checklist-domain, checklist-store-activity, checklist-store-core, checklist-store-media-authoring, checklist-store-media-decisions |
| checklist-store-media-decisions | Media decisions, rework, successor selection and terminal evaluation transactions. | checklist-domain, checklist-store-admission, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-media-authoring, checklist-store-media-deletion, checklist-store-projects, checklist-store-retention-effects |
| checklist-store-media-deletion | Media round deletion planning, history retirement, journaled cleanup and cursor pagination helpers (extracted from `checklist-store-media-decisions`). | checklist-domain, checklist-store-core, checklist-store-media-authoring, checklist-store-retention-effects |
| checklist-store-media-inspection | Bounded inspection of exact-version PCM, image and ISO movie bytes. |  |
| checklist-store-media-intake | Media intake plans, capture and publication transaction fragments. | checklist-domain, checklist-object-operations, checklist-store-admission, checklist-store-core, checklist-store-media-authoring, checklist-store-media-inspection, checklist-store-projects |
| checklist-store-media-service | Scoped media command composition, intake selection, decisions and leased media changes. | checklist-domain, checklist-object-operations, checklist-store-admission, checklist-store-communication-service, checklist-store-core, checklist-store-events, checklist-store-identity-access, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-project-service, checklist-store-projects |
| checklist-store-migrations | Embedded forward PostgreSQL migration ledger (`checklist-store-core/migrations`). | checklist-store-core |
| checklist-store-native | Native source capture, handoff, trusted desktop models, source archive verification and service settlement of interrupted upload commits (CL-784), the credential-free staged attachment recovery projection and live broker session reads (CL-787). | checklist-domain, checklist-object-operations, checklist-store-admission, checklist-store-claim-stale, checklist-store-core, checklist-store-events, checklist-store-projects |
| checklist-store-native-service | Native provider dispatch, witnessed observations and handoff reports. | checklist-domain, checklist-store-admission, checklist-store-authority, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-native, checklist-store-projects, checklist-store-routing, checklist-store-workspace-queries |
| checklist-store-operations | Background method routing, maintenance records and work health SQL. | checklist-domain, checklist-object-recovery, checklist-store-activity, checklist-store-core |
| checklist-store-owner | Owner inbox projections, request forms and cursor binding. | checklist-domain, checklist-store-core, checklist-store-projects |
| checklist-store-owner-service | Owner inbox snapshots, attention projections and admitted project settings. | checklist-domain, checklist-store-activity, checklist-store-admission, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-media-authoring, checklist-store-owner, checklist-store-projects, checklist-store-retention, checklist-store-review-mutations, checklist-store-workspace-queries |
| checklist-store-production-service | Background operation leases, retention runners, health work and private jobs. | checklist-object-recovery, checklist-store-activity-service, checklist-store-admission, checklist-store-backup-records, checklist-store-core, checklist-store-events, checklist-store-media-decisions, checklist-store-operations, checklist-store-projects, checklist-store-retention, checklist-store-retention-effects |
| checklist-store-project-service | Transactional project settings, ticket effects, Triage mutation and orchestration. | checklist-domain, checklist-store-admission, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-media-decisions, checklist-store-projects, checklist-store-retention, checklist-store-tickets, checklist-store-triage, checklist-store-workspace-queries |
| checklist-store-project-transfer | Project transfer serialization, staged objects, leased execution and materialization. | checklist-domain, checklist-object-operations, checklist-store-admission, checklist-store-core, checklist-store-events, checklist-store-projects |
| checklist-store-projects | Project metadata, effective policy, Epics and transaction-local project attribution. | checklist-domain, checklist-store-core |
| checklist-store-records | Sealed export projection registration and verified PostgreSQL application restore fencing. The restore SQL (`RESTORE_SQL`) lives in checklist-store-backup-records. | checklist-domain, checklist-object-recovery, checklist-store-backup-records, checklist-store-core |
| checklist-store-records-service | Admitted backup, restore and retention operations and runner transactions. | checklist-domain, checklist-store-admission, checklist-store-backup-records, checklist-store-core, checklist-store-identity, checklist-store-identity-access, checklist-store-retention |
| checklist-store-retention | Archive, purge and retention plan execution over a scoped transaction. | checklist-domain, checklist-store-admission, checklist-store-core, checklist-store-events, checklist-store-project-transfer, checklist-store-projects, checklist-store-retention-effects |
| checklist-store-retention-effects | Retention policies, removal fences, cancellation, cleanup preview updates and oversized record proofs. | checklist-domain, checklist-store-core |
| checklist-store-review | Review claim and evidence validation fragments. | checklist-council, checklist-domain, checklist-store-claim-stale, checklist-store-core, checklist-store-projects |
| checklist-store-review-batches | Immutable review batch preparation, claim dispatch, continuation, completion and batch projections (extracted from `checklist-store-review-mutations`). | checklist-domain, checklist-store-admission, checklist-store-authority, checklist-store-core, checklist-store-native, checklist-store-projects, checklist-store-review, checklist-store-review-mutations, checklist-store-tickets, checklist-store-triage |
| checklist-store-review-mutations | Review claims, signed response application, evidence, verdicts and completion. | checklist-domain, checklist-store-admission, checklist-store-authority, checklist-store-communication, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-media-decisions, checklist-store-native, checklist-store-projects, checklist-store-retention, checklist-store-review, checklist-store-tickets, checklist-store-triage |
| checklist-store-routing | Live session routing, receive grants and designation fences. | checklist-domain, checklist-store-core, checklist-store-projects |
| checklist-store-identity-access | Credential-bound store admission, authorization, MCP auth, session views, activity coverage, file scopes and broker requests. | checklist-container-folder, checklist-domain, checklist-store-activity-service, checklist-store-admission, checklist-store-agent-service, checklist-store-communication, checklist-store-communication-service, checklist-store-container-folder, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-media-decisions, checklist-store-native, checklist-store-projects, checklist-store-triage |
| checklist-store-container-folder | Which stored bindings fit the observed container folder, and binding, attaching and revoking them (CL-586, CL-1027). | checklist-container-folder, checklist-domain, checklist-store-core, checklist-store-identity |
| checklist-store-request-browser | Browser and owner-web Needs You visibility, search, form history, files and answer delivery. | checklist-domain, checklist-store-core, checklist-store-owner |
| checklist-store-ticket-browser | Browser and owner-web Tickets, Triages, Epics, ticket sections and visible note history read projections. | checklist-domain, checklist-store-core, checklist-store-workspace-queries |
| checklist-store-ticket-records | Browser and owner-web Triage stays/batches, ticket requests/health/earlier-files/sources/submissions and note/delivery read projections. | checklist-domain, checklist-store-activity, checklist-store-core, checklist-store-request-browser |
| checklist-store-project-access | Bound project reads, writes, and project transfer requests. | checklist-domain, checklist-store-admission, checklist-store-communication-service, checklist-store-core, checklist-store-identity-access, checklist-store-media-browser, checklist-store-project-service, checklist-store-project-transfer, checklist-store-projects, checklist-store-request-browser, checklist-store-ticket-browser, checklist-store-ticket-records, checklist-store-triage, checklist-store-workspace-overview, checklist-store-workspace-people, checklist-store-workspace-queries |
| checklist-store-workspace-overview | Browser and owner-web Overview, Summary and extended Project Info display projections (CL-865). | checklist-domain, checklist-store-core, checklist-store-ticket-browser, checklist-store-workspace-queries, checklist-wire-overview |
| checklist-store-workspace-people | Browser and owner-web Agents roster, work view, Received and Activity read projections (CL-865). | checklist-domain, checklist-store-core, checklist-store-workspace-queries, checklist-wire-people |
| checklist-store-workspace-queries | Shared SQL and query predicates for Overview, Summary and Activity workspace reads (CL-865). | checklist-domain, checklist-store-core |
| checklist-store-runtime | Store service composition and bound runtime types. | checklist-domain, checklist-integration-runner, checklist-integration-writeback, checklist-object-operations, checklist-store-activity-service, checklist-store-admission, checklist-store-agent-service, checklist-store-authority, checklist-store-backup-records, checklist-store-communication, checklist-store-communication-service, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-identity-access, checklist-store-identity-service, checklist-store-integrations, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-media-service, checklist-store-operations, checklist-store-owner-service, checklist-store-production-service, checklist-store-project-access, checklist-store-project-service, checklist-store-project-transfer, checklist-store-projects, checklist-store-records-service, checklist-store-retention, checklist-store-retention-effects, checklist-store-review-batches, checklist-store-review-mutations, checklist-store-routing, checklist-store-triage, dev:checklist-store-migrations |
| checklist-store-tickets | Ticket and prerequisite projections, relation and ticket mutations. | checklist-domain, checklist-store-core, checklist-store-events, checklist-store-projects, checklist-store-retention-effects |
| checklist-store-impact | Read-only dependency and owner decision forecasts for parallel dispatch. | checklist-domain, checklist-store-core, checklist-store-native, checklist-store-projects, checklist-store-tickets |
| checklist-store-triage | Triage membership, orchestration, projections and session authority reconciliation. | checklist-domain, checklist-store-core, checklist-store-events, checklist-store-impact, checklist-store-projects, checklist-store-tickets |
| checklist-server | Binary, process configuration, TLS, worker supervision, health and metrics. | checklist-api, checklist-api-backup, checklist-api-identity, checklist-api-integrations, checklist-api-registry, checklist-domain, checklist-integration-edge, checklist-integration-runner, checklist-integration-writeback, checklist-object-delta, checklist-object-operations, checklist-store-activity-service, checklist-store-admission, checklist-store-core, checklist-store-integrations, checklist-store-migrations, checklist-store-records, checklist-store-runtime |
| checklist-client | Scoped server commands, MCP, broker admission and operation replay. | checklist-client-session, checklist-client-transport, checklist-container-folder, checklist-domain |
| checklist-client-session | Origin-bound server and agent sessions, bearer credentials, command admission, query projections and scoped event streams. | checklist-client-transport, checklist-domain |
| checklist-client-transport | Bounded client HTTP, signed object transfers, MCP channel and SSE framing, and endpoint health. | checklist-domain |
| checklist-desktop-core | Platform-generic desktop core boundary for macOS, Windows (WebView2), and Linux (`wry`): pinned-origin `AppConfig`, `OwnerKeyStore` P-256 signing & refresh credentials, `PageSurface`/`AdminDesk` scope checks, `DesktopHostHooks` (including auto-update stream hooks), `DesktopTransport`, and protocol v1 `DesktopBridge` for `apps/web/desktop-adapter.js` (`CL-1021`). | checklist-client-transport, checklist-domain, checklist-wire |
| checklist-cli | Command parsing and dispatch for the CLI executable. | checklist-cli-container-host, checklist-cli-host, checklist-cli-native, checklist-client, checklist-integration-bridge, checklist-integration-core |
| checklist-dev-features | Opt-in workspace dev/test feature unification (all dependencies optional under `difftest-fixture`; no library or binary targets). | checklist-api-catalog, checklist-api-registry, checklist-api-registry-core, checklist-client-session, checklist-difftest-support, checklist-domain, checklist-object-operations, checklist-object-recovery, checklist-server, checklist-store-project-service, checklist-store-runtime, checklist-test-pg, checklist-transfer-edge |
| checklist-test-pg-macros | Zero-dependency attribute proc-macros (`#[pg_test]`, `#[integration_test]`) for non-killing PG test skip guards (CL-1017). |  |
| checklist-test-pg | Shared disposable PostgreSQL 19 test database bootstrap, template cloning and non-killing skip helpers (`difftest-fixture` feature only; empty in release builds, CL-1017). | checklist-store-core, checklist-store-migrations, checklist-test-pg-macros |
| checklist-difftest-support | Shared precompiled test harnesses (identity, assembled HTTP, browser reader/wire-proxy, S3 stub, loopback HTTPS) compiled once for `checklist-difftest` (`difftest-fixture` feature only; empty in release builds, CL-1017). | checklist-api, checklist-api-registry, checklist-client, checklist-domain, checklist-object-operations, checklist-server, checklist-store-activity-service, checklist-store-admission, checklist-store-core, checklist-store-identity, checklist-store-media-service, checklist-store-runtime, checklist-test-pg, checklist-transfer-edge |
| checklist-difftest | Fixtures, baseline driver, normalized traces and comparisons. | checklist-domain, checklist-quality-compiler, dev:checklist-api, dev:checklist-api-backup, dev:checklist-api-base, dev:checklist-api-identity, dev:checklist-api-objects, dev:checklist-api-registry, dev:checklist-client, dev:checklist-client-transport, dev:checklist-container-folder, dev:checklist-difftest-support, dev:checklist-object-delta, dev:checklist-object-operations, dev:checklist-object-recovery, dev:checklist-server, dev:checklist-store-activity, dev:checklist-store-activity-service, dev:checklist-store-admission, dev:checklist-store-agent-service, dev:checklist-store-authority, dev:checklist-store-backup-records, dev:checklist-store-communication, dev:checklist-store-communication-service, dev:checklist-store-core, dev:checklist-store-events, dev:checklist-store-identity, dev:checklist-store-identity-service, dev:checklist-store-media-authoring, dev:checklist-store-media-decisions, dev:checklist-store-media-intake, dev:checklist-store-media-service, dev:checklist-store-migrations, dev:checklist-store-native, dev:checklist-store-native-service, dev:checklist-store-owner-service, dev:checklist-store-project-service, dev:checklist-store-project-transfer, dev:checklist-store-projects, dev:checklist-store-records, dev:checklist-store-records-service, dev:checklist-store-retention, dev:checklist-store-runtime, dev:checklist-store-triage, dev:checklist-test-pg, dev:checklist-transfer-edge, dev:checklist-web-core |
| checklist-api | HTTP route composition, authorization and admission | checklist-api-base, checklist-api-catalog, checklist-domain, checklist-store-activity-service, checklist-store-admission, checklist-store-agent-service, checklist-store-backup-records, checklist-store-core, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-native, checklist-store-owner-service, checklist-store-projects, checklist-store-runtime |
| checklist-api-base | HTTP transport bounds, request-body frame admission and output budgets (moved from checklist-server, CL-787), JSON framing, strict JSON/header/communication helpers and bounded responses | checklist-domain, checklist-store-core, checklist-wire |
| checklist-api-identity | Identity and host attestation HTTP dispatch, including the trusted host broker routes (desktop observations and T3 machine leases, moved from checklist-api by CL-801) | checklist-api-base, checklist-domain, checklist-store-admission, checklist-store-core, checklist-store-identity, checklist-store-runtime |
| checklist-api-integrations | Setup HTTP routes, one-use non-journaled credential staging, closed MCP tool definitions/dispatch, and workspace git-remote/Sentry scope suggestions for external integrations (CL-751). | checklist-api-base, checklist-domain, checklist-integration-bridge, checklist-integration-core, checklist-integration-edge, checklist-integration-gitea, checklist-integration-github, checklist-integration-sentry, checklist-integration-writeback, checklist-store-admission, checklist-store-core, checklist-store-events, checklist-store-identity, checklist-store-identity-access, checklist-store-integrations, checklist-store-projects, checklist-store-routing, checklist-store-runtime, dev:checklist-test-pg |
| checklist-api-objects | Object command, upload, download, and external-reference HTTP handlers | checklist-api-base, checklist-domain, checklist-object-census, checklist-object-operations, checklist-object-recovery, checklist-store-admission, checklist-store-core, checklist-store-runtime, dev:checklist-store-migrations |
| checklist-api-backup | Private operator backup, restore, export, and object-retention owner command and worker execution | checklist-api-objects, checklist-domain, checklist-object-operations, checklist-object-recovery, checklist-store-admission, checklist-store-backup-records, checklist-store-core, checklist-store-runtime |
| checklist-api-catalog | Static MCP tool catalog, compatibility and media schemas, and agent action metadata. | checklist-domain, dev:checklist-api-base |
| checklist-api-commands | Command HTTP routes, identity/records/media/communication/project/workflow/review command dispatch, and durable operation receipt waiting. | checklist-api, checklist-api-catalog, checklist-api-integrations, checklist-api-registry-core, checklist-domain, checklist-integration-intake, checklist-integration-runner, checklist-store-admission, checklist-store-agent-service, checklist-store-core, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-owner-service, checklist-store-projects, checklist-store-runtime, dev:checklist-store-migrations |
| checklist-api-mcp | MCP `/mcp` HTTP/SSE transport, JSON-RPC exchange, tool dispatch, and output framing | checklist-api, checklist-api-base, checklist-api-catalog, checklist-api-integrations, checklist-api-objects, checklist-api-registry-core, checklist-domain, checklist-store-activity-service, checklist-store-admission, checklist-store-communication-service, checklist-store-core, checklist-store-projects, checklist-store-runtime |
| checklist-api-reads | HTTP read/stream routes and media, records, activity, workflow, compatibility, human-request, and project named query dispatch. | checklist-api, checklist-api-base, checklist-api-integrations, checklist-api-registry-core, checklist-domain, checklist-integration-intake, checklist-store-activity-service, checklist-store-communication-service, checklist-store-core, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-projects, checklist-store-runtime |
| checklist-api-registry | Thin HTTP/MCP application router assembly and route inventory | checklist-api, checklist-api-backup, checklist-api-base, checklist-api-catalog, checklist-api-commands, checklist-api-identity, checklist-api-integrations, checklist-api-mcp, checklist-api-objects, checklist-api-reads, checklist-api-registry-core, checklist-domain, checklist-integration-core, checklist-integration-edge, checklist-integration-gitea, checklist-integration-runner, checklist-object-operations, checklist-object-recovery, checklist-store-admission, checklist-store-agent-service, checklist-store-core, checklist-store-integrations, checklist-store-media-authoring, checklist-store-media-decisions, checklist-store-media-intake, checklist-store-owner-service, checklist-store-projects, checklist-store-runtime, dev:checklist-store-migrations |
| checklist-api-registry-core | Shared registry configuration, HTTP framing/wire helpers, query validation, receipt wait primitives, and command/read dispatch trait | checklist-api-base, checklist-api-catalog, checklist-domain, checklist-object-operations, checklist-store-activity-service, checklist-store-admission, checklist-store-core, checklist-store-media-authoring, checklist-store-projects, checklist-store-runtime, dev:checklist-store-media-decisions |
| checklist-cli-claude-lineage | Host-verified Claude transcript compaction lineage and call-matching primitives (CL-839). |  |
| checklist-cli-codex-rollout | Bounded proof of a Codex thread from its provider's held rollout and recorded workspace. |  |
| checklist-cli-container-host | Nalgrove container host admission: container, provider parent, stdio holders (pipe or Unix socket), conversation ID, descriptor handoff, MCP serving for each conversation, workspace file staging and Git source capture (Linux service) | checklist-cli-capture, checklist-cli-codex-rollout, checklist-cli-container-folder, checklist-cli-container-relay, checklist-cli-host, checklist-cli-native-proof, checklist-client, dev:checklist-domain |
| checklist-cli-container-folder | Host side of a bound container folder: the marks read from the open folder (Linux), the question to the server, the `project_workspace_bind` tool and the plain words for an agent without a usable binding (CL-1027). | checklist-cli-capture, checklist-client |
| checklist-cli-container-relay | Container host delivery hints, live-channel registry, inactive-target notices, the bounded T3 Claude inbox wake and the host's `docker inspect` and Docker scope parsing. | checklist-cli-claude-lineage, checklist-cli-container-folder, checklist-client |
| checklist-cli-file-proof | Machine-host workspace file/folder containment, hashing, <= 60s owner_workspace envelope signing and macOS file-proof socket for attachment_reference_save (CL-926). | checklist-cli-host, checklist-domain |
| checklist-cli-host | Trusted machine host provisioning and MCP stdio shim | checklist-cli-native-proof, checklist-cli-skill-status, checklist-client |
| checklist-cli-skill-status | Read-only worker skill diagnostics that the MCP stdio shim adds to `service_info` (CL-330). | checklist-client-transport |
| checklist-cli-native | Machine broker dispatch, supervision and desktop routing | checklist-cli-capture, checklist-cli-file-proof, checklist-cli-host, checklist-cli-native-claude, checklist-cli-native-codex, checklist-cli-native-proof, checklist-client |
| checklist-cli-native-claude | Claude CLI and desktop observations and relay transport | checklist-cli-native-proof, checklist-client |
| checklist-cli-native-codex | Codex CLI and desktop observations and capability checks | checklist-cli-native-claude, checklist-cli-native-proof, checklist-client |
| checklist-cli-native-proof | Shared desktop lifecycle proof, macOS and procfs process observations, descriptor holder scan and Linux Unix socket peer query | checklist-client |
| checklist-cli-capture | Source capture, contained path opens and machine-signed registration | checklist-client, checklist-domain |
| checklist-object-backup-root | Local encrypted backup-root filesystem storage, openat2 containment, FICLONE reflink staging, and blocking age streaming crypto |  |
| checklist-object-census | Scope-bound managed-file missing census, cursor sealing, and historical catalog absence inspection | checklist-object-operations |
| checklist-object-operations | Versioned object operations, exact storage, and file proof | checklist-object-backup-root, checklist-store-media-inspection |
| checklist-object-recovery | Backup orchestration, portable publication, and cleanup | checklist-object-delta, checklist-object-operations, checklist-store-events |
| checklist-object-delta | CL-697/CL-704 incremental object sealing, WAL checkpoints, delta manifests, retirement planning, verified manifest streaming, and portable export object staging | checklist-object-operations |
| checklist-transfer-edge | Transfer serving, Prometheus metrics, structured tracing spans, and its `checklist-transfer-edge` binary entry point (`CL-1020`). | checklist-domain, checklist-object-operations |
| checklist-wire | Portable JSON admission, MCP catalog and recovery, evidence contracts and browser media and write wire types. Re-exports communication and browser read modules for existing consumers. | checklist-wire-communication, checklist-wire-reads |
| checklist-wire-overview | Portable Overview, Summary and extended Project Info wire DTOs and decoders (CL-865). | checklist-wire-reads |
| checklist-wire-people | Portable Agents work-view, Received and Activity wire DTOs and decoders (CL-865). | checklist-wire-reads |
| checklist-wire-reads | Portable browser selector, JSON input and closed read route/query/DTO contracts extracted from `checklist-wire` (CL-865). |  |
| checklist-wire-communication | Message purposes, expected responses, inbox projections, delivery receipts and wake context. |  |
| checklist-web-core | Portable WebAssembly decoding for scoped browser projections | checklist-domain, checklist-wire-overview, checklist-wire-people |
| checklist-web-gateway | CL-552 private browser sessions, route mapping and bounded gateway proxy | checklist-domain |
| checklist-quality | Source analysis, quality policy and the baseline ratchet | checklist-quality-compiler, checklist-quality-sql |
| checklist-quality-compiler | Clippy execution and compiler receipt validation |  |
| checklist-quality-sql | SQL query extraction and catalog completeness analysis |  |
<!-- /quality-crate-map -->

The compiler audit refuses any resolved path package outside workspace membership before compiling and audits every workspace member unit.
It checks rustc dep-info for every Cargo artifact, including fresh units, and refuses missing or unreadable dep-info or unaudited reads of any repository file. It identifies repository ancestry by filesystem identity and excludes the unit's own Cargo build output and registry cache sources.

The runtime composes the store area crates. Credential-bound project access calls the project and
transfer services. The core crate runs supplied migrations, while `checklist-store-migrations` embeds
the migration ledger from `checklist-store-core/migrations` for the server and tests.
The registry and two reserved difftest files still use the remaining façade paths during the
listener hand-in. Other callers use the area crates directly.
The checker reads the marked rows. The `dev:` prefix limits an edge to a dev-dependency.
`checklist-dev-features` is an opt-in example-only workspace crate whose `difftest-fixture` feature
unifies shared dev/test dependency features across server build, check, test and service-gate
commands (CL-850). `checklist-quality` enforces that it keeps `default = []`, zero unconditional
dependencies and no library or binary targets so release builds (including `server/Dockerfile`)
remain byte-identical and never activate `tokio/test-util` or `difftest-fixture`.

HTTP route composition delegates identity dispatch and object transport to their surface
crates. Both use the same HTTP framing and bounds.

The CLI delegates trusted provisioning and the MCP stdio shim to `checklist-cli-host`
and native broker and desktop routing to `checklist-cli-native`. Native routing uses
the Codex and Claude observation crates and shares desktop lifecycle proof and macOS
process checks with them. `checklist-cli-capture` owns pinned workspace capture and
signed source registration.

The quality checker owns source analysis and the ratchet. Its compiler crate collects
Clippy diagnostics and validates compiler receipts.

Workspace metadata and the toolchain pin live under `server/`. Shared domain DTOs have
separate modules from persistence and HTTP. Swift needs no Rust library or direct database
driver. The active macOS Swift package lives under `apps/macos/` (the pre-cutover root
local Swift/SQLite package was retired by owner direction on 28 December 2026).

The Linux release build binds `checklist-server` to its exact stripped
`checklist-transfer-edge` artifact. It builds the edge first, records its
SHA-256 in the server, and checks `checklist-server --transfer-edge-sha256`
against the edge before exporting either artifact. An edge-only change produces
a distinct server release identity for the protected forward and rollback
permits. The `binaries` and `fix35-binaries` targets export the same server bytes.

The WebAssembly build can reuse domain JSON framing through `checklist-domain` with
default features disabled. Run `cargo check --locked -p checklist-domain --no-default-features
--target wasm32-unknown-unknown` under `server/`. The default feature set supplies the
native identity verifiers and the complete domain API to the server and CLI.
Build the browser decoder with `cargo build --locked --release -p checklist-web-core
--target wasm32-unknown-unknown`. It exports the project and scoped ticket list decoders
for the HTTP `data` envelopes. The browser transport handles authorization and response
status before passing a bounded successful response to this module.
Run `bash apps/web/build.sh` with `wasm-bindgen-cli` 0.2.130 to prepare the static web
assets under `server/target/wasm32-unknown-unknown/web-packages` and print the immutable
package path. The build writes internal `asset-manifest.json` metadata at that root.
Its only keys are `schema_version` (1) and `files`, a strictly path-sorted list of up to
256 records with `path`, `media_type`, `bytes` and lowercase hex `sha256`. The build and
Fleet verify the complete inventory. The Mac scheme handler pins that list when the page
opens and checks each requested file against it before serving the bytes. Neither client
serves the metadata. Only regular files with flat ASCII names are admitted. The six
required files are `index.html`, `style.css`, `manifest.webmanifest`, `main.js`,
`checklist_web_core.js` and `checklist_web_core_bg.wasm`. Other runtime modules may use
`.js`, `.css` or `.wasm`. Keep test scripts under `testing/` or name them `*.test.js`.
Fleet retains the four fixed inventories for verifying releases built before this format.

On macOS, `ChecklistApp` opens [shared pages](ui.md#shared-pages-and-recovery)
through `ChecklistSharedWeb`. Each page loads verified assets from the
signed app bundle in a nonpersistent web view at
`checklist-app://localhost`. The [desktop host](shared-mac-web.md#cross-platform-desktop-host-contract-web-mac-windows)
uses the window’s existing client and its reconciled event stream. Browser
sessions and owner credentials stay outside the page.

Set `CHECKLIST_WEB_APP_DIR` on the Mac to the reviewed release directory
whose manifest matches `apps/macos/Bundle/WebApp.sha256`. The staging and
installation checks reject missing, extra or changed files. Run
`swift test --package-path apps/macos --filter ChecklistSharedWebTests` on
the Mac. A scripted project and generated clips exercise rendering, verified
ranges, playback and live updates. The tests sample rendered pixels and use
an offscreen window for video. Tests that need web assets skip if neither
the environment variable nor the package’s WebApp directory is present.

The browser uses same-origin project and ticket GETs and a bounded streaming
read of `/v1/events`. It coalesces invalidations during an active read, reconciles
the visible project and ticket page before advancing its replay cursor, and keeps
that page visible during a live refresh timeout, overload response or server error.
An explicit authorization refusal clears the page and stops live updates.
The [private web client contract](web-client.md) specifies the gateway, separate browser
authority and deployment qualification for CL-552.


## Code quality limits

| Measurement | Rust | Swift | Basis |
| --- | --- | --- | --- |
| Source file | 500 | 400 | Keep the Rust limit. SwiftLint warns at 400. |
| Test file | 700 | 700 | Keep the project limit. |
| SQL migration file | 400 | | Keep the project limit. |
| Function or method code lines | 60 | 50 | Keep Rust below Clippy's 100. SwiftLint warns at 50. |
| Cognitive complexity | 15 | 15 | SonarSource uses 15. Clippy defaults to 25. |
| Cyclomatic complexity | | 10 | SwiftLint warns at 10. |
| Function arguments | 6 | 5 | Keep Rust below Clippy's 7. SwiftLint warns at 5. |
| Block nesting depth | 3 | 3 | Clippy documents 3 as an example. Apply the same ceiling to Swift. |
| Type body code lines | | 250 | SwiftLint warns at 250. |
| Type nesting depth | | 1 | SwiftLint warns above one enclosing type. |
| Function nesting depth | | 2 | SwiftLint warns above two enclosing functions. |
| Crate or module non-test lines | 5,000 | 5,000 | The measured median was 2,562 lines and 43 of 53 Rust crates were below 5,000. |
| Test target lines | 5,000 | 5,000 | Keep the project limit. |

Sources checked 3 December 2026. [Clippy configuration](https://doc.rust-lang.org/clippy/lint_configuration.html),
[Clippy nesting example](https://rust-lang.github.io/rust-clippy/master/index.html#excessive_nesting),
[SwiftLint metrics](https://realm.github.io/SwiftLint/rule-directory.html),
[SonarSource cognitive complexity](https://www.sonarsource.com/docs/CognitiveComplexity.pdf).

Rust nesting uses Clippy diagnostics. The Swift checker measures block depth inside a callable body and
counts enclosing type and function declarations separately. It counts code inside type bodies, including
extensions and protocols. Swift cyclomatic complexity counts control-flow branches and adjusts for
switch fallthrough. The existing Swift cognitive-complexity measurement also counts logical and ternary
operators.

The owner approved a one-time baseline for findings captured at the start of the 3 December 2026 limits-2
run. The corresponding entries carry `added = "2026-12-03 limits-2"` and individually measured caps. The
ratchet rejects later growth. The staged comparison uses the reviewed baseline for this transition and
returns to comparing against the previous committed baseline after landing.

## Request and worker flow

1. The edge authenticates a distinct owner, agent or machine issuer. Resolve project grant,
   binding and current generations before body-dependent work. Convert the request to a typed
   command. Recheck authority with the command's transaction and before each external effect.
2. A read selects a bounded projection. A write locks its invariant targets, validates revisions
   and commits the mutation, outcome, history and any pending deliveries together. No S3,
   provider, DNS or backup I/O occurs inside a domain write transaction. A lost reply resolves
   through the original command ID.
3. A durable operation runs expensive or external work in bounded steps. Use leased
   PostgreSQL queues for accepted operations, object verification/cleanup, backup and delivery.
   A maintenance lane claims DB-defined due work for retention and advisory work health.
   Work health starts no agent turn. Worker restarts reclaim expired leases. Each worker uses
   its attempt fence on completion and has a bounded retry policy. See [locking](schema.md).
4. Committed events and delivery receipts feed invalidation and the client event stream.
   `NOTIFY` wakes a read of durable state. A late or missed notification loses no history.
   Provider results are durable, separately attributed observations. An accepted push is
   distinct from an acknowledgment by the intended agent session.

The first deployment runs one server instance against a pinned authoritative primary.
There is no automatic failover. A database switch fences admissions until continuity or
explicit recovery is verified. Rolling replacement quiesces admission and drains leases.
A multi-instance topology needs the same race, revocation and recovery tests before use.
See [database recovery](cache.md#database-switch-and-recovery).

## Domain compatibility

Keep status category, ticket readiness, assignment, claim authority, Triage membership and
the primary Epic independent. Only actual Done satisfies a required prerequisite. It gates
claim, pickup and completion, and leaves Ready and Queue available. Each Triage has one
actual conversation or is a plan. Handling moves memberships by the existing rules, without
changing the ticket's Epic. Passing siblings complete independently unless an effective
project policy explicitly holds them. Review binds exact targets, gates, contributors and
fresh verdicts. Eligibility never follows from a display name or a timeout. Owner actions,
agent actions and service observations retain different provenance. The Swift
[domain](../domain.md), [work authority](../work-authority.md), [Triage](../triage-orchestrators.md)
and [MCP](../mcp-contract.md) contracts are the compatibility baseline where the server plan
does not change observable behavior.

## Clients and native work

- The Swift app keeps native views, accessible interaction, view state, drafts, file picking
  and preview, private owner credential files and Secure Enclave enrollment, and intentional local native actions.
  It sends network requests through a transport adapter with current view cancellation and
  reloads an affected projection after SSE. Define draft scope as server ID, incarnation,
  project and entity. Preserve drafts on disconnect and require confirmation before rebinding
  a draft to another installation. App notifications reflect server receipts and local settings.
- The Rust CLI exposes the command API and operation status. The stdio MCP shim detects
  supported native session context, enrolls or reconnects and forwards typed calls over HTTPS.
  Protocol stdout is reserved for MCP. Diagnostics go to stderr. CLI and shim credentials
  do not include a server filesystem or PostgreSQL grant.
- The machine host initiates outbound HTTPS only. It has a separately enrolled machine
  credential and limited provider/workspace bindings. It submits native evidence, leases only
  its own delivery jobs and reports native results. Project root identities are relative to a
  registered machine and workspace. Resolve symlink/case/overlap and capture source bytes on
  that machine using a local grant. The server never trusts a remote pathname as local input.
- Package 6A qualifies real CLI enrollment, claim and submit against the 3I assembled
  registry, including the 3D submit provider. Linux provider startup capture and OS peer
  verification sit outside the conversation workload. The broker reuses the existing
  identity service and stdio MCP channel. Package 6B can reuse the OS peer checks
  after independently binding the T3 thread to the backing provider process.
- The Mac host owns separate Codex desktop queue and Claude peer-relay adapters.
  Qualify each in 6C with exact recipient generations, provider acceptance, native
  reply and explicit acknowledgment. The existing Codex queue exception is only for
  the enrolled desktop `source=vscode` route and a note no older than 1 hour, created
  after this route became active. Check the signed running app host executable. A
  pending queue item prevents a second. Opening an unloaded thread remains bounded
  to once per 300 s and follows a dispatch pass. Preserve the subagent, `codex exec`,
  active rollout use, thread/last-argument and unreadable process refusals. Keep
  the bounded observation period, the unknown result if later execution consumes
  the item, and the note timestamp even when the queue item outlives its note gate.
  Work health sends no Codex queue item. Verified closure requires both exact
  process and registry evidence. Both adapters keep MCP pickup as the fallback.
  The dispatch lease and effect rows hold the scoped intent on the server.
  The Mac broker observes and calls the local provider outside that transaction.
  It returns typed receipts over the existing machine HTTPS channel. The
  component gate uses synthetic provider facts and a disposable PostgreSQL
  store. Installed app pins and observed route qualification are separate.
- Package 6D owns provider-native machine scope checks and exact source capture.
  It captures dirty and untracked inputs, declared links and immutable digest
  manifests from the authorized workspace. Upload versions and bind that exact
  manifest into submit and review evidence over the 3I assembled routes. The server
  never opens a machine path.
- Package 6E owns Codex composer handoff, native thread create/attach and adapter
  outcomes. The signed app prepares the composer. Owner Send is a separate receipt.
  An authorized agent's own `codex_app.create_thread` host tool may create a thread.
  Record only the actual host-returned identity. Attachment grants no claim. Unavailable,
  refused or failed routes keep the composer fallback. No server-side hidden
  model runtime, schedule or chat launch is added. See [packages](work-breakdown.md).

## Deployments

| Surface | Local | Nalgrove |
|---|---|---|
| Server | `deploy/local/` Compose. HTTPS on loopback (trusted local CA or operator-supplied certificate). | `deploy/nalgrove/` Fleet source. Checklist serves TLS directly on TCP 8443. The backend network is private. |
| Database | Private Compose network and persistent PostgreSQL volume. | Private PostgreSQL service and SSD volume. Only the declared application, migration, recovery, dump and qualified transfer-edge logins can connect alongside the database administrator. |
| Objects | The local bundle uses Garage 2.6.0 on a private network. The loopback TLS transfer profile must qualify before serving real objects. | Separate Caddy object origin and enforcing transfer edge with a restricted SigV4 surface. Caddy preserves the signed authority, path, query and headers. PostgreSQL and raw S3 ports remain private. |
| Access | Same pairing and agent grants as a network deployment. | Owner app over the approved private route. Container agents use the same HTTPS API on TCP 8443. The qualified private Checklist browser origin and selected operator views use Authelia. Client API and S3 routes use Checklist and SigV4 authentication. |
| Operations | Named volumes, configurable private backup root and explicit bootstrap. | Pin images by digest. Kuma checks liveness and private readiness. Give the recovery worker its own identity and mount the backup root at `/mnt/pool/backups/checklist` on the HDD pool, separate from the live SSD volumes. Backrest's nightly `/srv/appdata` snapshot covers configuration. Phase 8 qualifies the mount, reachability and denied access. |

The recovery worker publishes incremental backup generations (`storage_format =
'incremental_v2'`, migration `070232`, CL-704) as independent binary `age` X25519
streams. Managed objects are sealed once into a content-addressed store under
`system/objects/<object_id>/<sha256>` (migrating from legacy `full_v1` generations
via Linux `FICLONE` reflink or raw ciphertext copy without re-reading Garage or
re-encrypting). Outside the capture barrier the idle worker checks up to 2,048
object IDs in index order and pre-seals up to 64 objects per turn. It resumes
at the first unprocessed ID and wraps at the end. An empty check defers only
the next candidate read for 15 seconds. Orphan cleanup checks its own page
of up to 2,048 seals on each idle turn, ordered by object ID and digest.
A restart resets both cursors. Queued work and the readiness guard keep
their normal cadence.
Capture still seals every missing object in its snapshot.

Each generation inserts only delta bookkeeping rows
into `backup_generation_deltas` and `backup_objects`, persists its parent
generation, `end_lsn`, `base_backup_name`, `object_manifest_digest` and per-phase
timing/delta telemetry (`backup_create` operation receipt and `diagnostics_summary`),
and narrows the capture barrier to hold removals only for objects still unsealed in
`backup_capture_locators`, releasing each object immediately as its 128-object
batch seals. When `backup_wal_state_dir` is configured against Fleet's continuous
sealed WAL archive (`wal-ledger.jsonl` / `base-ledger.jsonl`), capture pairs its
`REPEATABLE READ` snapshot with a matching `pg_create_restore_point` / LSN under
a sub-millisecond `epic_reference_fence` hold and writes a
`checklist-wal-checkpoint/1` database descriptor instead of running `pg_dump` on
production; `restore_preview` / `restore_create` authenticate the manifest,
checkpoint descriptor, WAL ledger coverage, and sealed managed objects before
returning `WAL_CHECKPOINT_HOST_RESTORE_REQUIRED` with the verified host PITR
coordinates. Otherwise capture falls back to an exported-snapshot `pg_dump` and
isolated `pg_restore` preview/create. The signed installation setting
`backup_keep_count` defaults to 2, and retirement reclaims unreferenced sealed
objects crash-safely via `backup_sealed_objects.retiring_by_backup_id`. See
[backup and migration](objects.md#backup-and-migration).

The HTTP binary hosts the logical operation and advisory observation workers on
its Tokio runtime. Fleet invokes `checklist-server --private-backup-worker-btrfs-fd`
with fd 3 already open on the verified backup directory. The worker owns the
recovery directory handle and its operation scratch. Run it with a separate
operator identity and configuration. Give only that worker the private backup root,
an absolute private `work_dir`, an absolute `backup_pg_dump` and an absolute
`backup_pg_service_file` with the `checklist-backup` service. Give it an absolute
`backup_age_identity_file` path to the worker-only mode-0600 identity. Keep that
identity with the recovery configuration in the encrypted Backrest snapshot.
Only private worker scratch holds decrypted restore files. It names scratch by the
original operation UUID. The HTTP process serves metadata and authorizes work.
The worker holds both a process-local scratch file lock and a PostgreSQL advisory
lock. It atomically publishes `ready` followed by a newline at
`/run/checklist-recovery/ready` after validating authority and storage and checking
the held lock connection. Capture, prune, portable publication and byte cleanup use separate leased
work from the logical HTTP workers. A crashed worker reclaims the original
operation and its recorded byte effects. For managed restore, give only the
private worker a mode-0600 `work_dir/restore-postgres` file containing the
isolated maintenance database URL. Add `checklist-restore` to the private libpq
service file, pointing at the same PostgreSQL server and recovery role. The
worker finds `pg_restore` beside `pg_dump`. Use a recovery role that can create
databases on the isolated PostgreSQL instance. Provision no application ingress
for that instance. The worker creates a fresh private database per restore and
retains a fenced copy only after successful create verification. Preview retires
its temporary database and staging directory. An interrupted copy stays private
for operator inspection. The worker reconciles terminal source holds after the
prior restore no longer uses the backup.

Object deltas (CL-697): Fleet invokes `checklist-server --seal-object-delta-btrfs-fd BASE[,DELTA=SHA256...]`
via `checklist-recovery-guard` with fd 3 already open on the verified backup root
(matching `--private-backup-worker-btrfs-fd` with no pathname fallback); `--seal-object-delta`
remains the non-descriptor local mode. Both modes verify the pinned installation identity and
primary status before sealing every live managed object that the verified generation `BASE` and the
listed earlier deltas (each pinned by its manifest SHA-256) do not hold with the
same size and digest, to `system/backups/<delta>/managed/<object>`, writing the
sealed manifest `system/backups/<delta>/manifest/<delta>`, and printing a receipt.
It only reads the store, so a protected upgrade can cover the live inventory with
a base plus small deltas instead of a full capture.

Scheduled backups: when the API settings have `backup_interval_hours` (1 to
168; production uses `1` under CL-704), the HTTP process checks every 30 seconds.
It admits one ordinary installation-wide `backup_create` as the setup principal
`service:backup-schedule` when no `backup_create` is queued or running, the
newest complete verified generation started at least one interval ago, and the
last scheduled attempt is past its retry wait (15 minutes when
`backup_interval_hours == 1`, 1 hour otherwise). The private worker runs it like
an owner backup and records `origin=service`. A failed capture keeps its failure
code in backup attention. Every failed attempt, interrupted attempts included,
waits one retry period, and the next attempt logs its code. A refused check pauses
the checks for 1 hour in memory and logs one warning. Without the setting the
server starts no backup.

Work health: the same 30-second turn checks the due tickets. It sends notes only
with `work_health_notes = true`; without it the check keeps its state
([notes switch](../work-health.md#notes-switch-cl-829-cl-834)).

Background work of the HTTP process (CL-886): three loops share the guarded primary
connection and never wait for each other. One checks the primary every 5 seconds, one
runs the job lanes, and one runs the maintenance turn every 30 seconds, one turn at a
time. Every pass and turn checks the primary first. The loop that finds it lost blocks
the stores, and all three end with whatever they were doing, so a long ticket clean-up
neither delays a job nor hides a lost primary.

A removal check covers a run from its start to its receipt
([contract](../mcp-contract.md)), so an operation stores the removal epoch when it
starts. It has read nothing before. A purge or round deletion while it waits ends it
only when its intent names a removed record; the purge or round deletion does that
itself (retiring queued or running previews and refusing open writes). A removal
during the run drops the result, because it can hold removed data:

- An operation that writes only in the transaction that finishes it is queued again and
  reads the records that remain. This does not count as an attempt.
- An operation started with `start_resumable_operation` can have committed a part. It
  fails with `OPERATION_INTERRUPTED` and an unknown outcome, readable for 30 days.
  Reports, batch verdicts, exports and prunes are recoverable by a replay. After
  `media_round_delete`, read `media_round_deletion_get`; after `backup_create`,
  `restore_preview` or `restore_create`, inspect the backup or restore state before
  starting a new command.

Media round deletion (CL-828): the search for the stored command answers that name
the round reads every finished answer of the project once, before any fence
(`checklist-store-retention-effects`, `receipt_scan.rs`). One statement reads 2,500
commands or 16 MiB of payloads. A slice takes about 750 ms, and one worker pass runs up
to five. The job loop waits for the whole pass: for about 4 to 7 s it claims no other
job. Then the deletion waits 2 s and the others get their turn. Up to eight unfinished searches stay in the memory of the
process; a restart or another worker starts them again. Under the corpus fence only the commands that a transaction wrote
after the first snapshot are read again (`write_xid`, CL-682), and the exact match
then tests each command that was found.

Application ingress uses separate external files for the identity verifier, command
admission and cursor keys. Set `identity_key_file`, `admission_key_file` and
`cursor_key_file` together. Pin `server_id` and `store_incarnation` on a network
primary, and use the published HTTPS `origin` for owner signatures and MCP. A
numeric loopback primary may use the identity already recorded in an initialized
disposable store. Initialization on startup requires both pinned IDs. Configure
`transfer_origin` only for a qualified private transfer edge.

The API and private recovery process open PostgreSQL connections on demand.
Their main SQLx pools start empty, allow 28 connections with an identity key
(reserving a separate 4-connection delivery-hint pool so hint-stream egress
checks do not queue behind saturated API queries) or 8 without one, and keep
the 5-second checkout timeout. SQLx periodically
retires connections idle for 60 seconds. Its FIFO queue can rotate a few
regular probes through all the connections left by a burst. On return, the
pool also sheds capacity above the last minute's observed peak concurrent
use plus one spare. The spare is eligible for normal idle retirement too.
This leaves checked-out work, advisory locks, agent sessions and streams
intact. The API process also opens a
9-connection worker pool (one connection holds the primary guard and one serves the
maintenance turn), a 4-connection integration pool, a
4-connection delivery-hint pool and a listener pool with one connection each for
change wakes, routed job-ready wakes (CL-714) and, with a web gateway, browser
authority. The private recovery process adds one job-ready listener connection,
and each transfer edge keeps 2. With an identity key and a web gateway the API
process can reach 48 connections. The recovery process can reach 9 (29 with an identity
key) and each transfer edge 2. CL-759 raised the production primary to
`max_connections = 64`, leaving 61 slots after 3 superuser reservations. These
ceilings can exceed that budget if every pool fills at once. On 19 December 2026
before CL-714 and the integration rollout, idle use was 20 (15 API including
2 listeners, 3 recovery, 2 edge). Check aggregate peak use and leave room for
maintenance before adding pools or instances.
Keep the services running for first requests, delivery and scheduled backups.

Use `GET /health/live` for process liveness. Keep the phase-0b `/healthz` and `/readyz`
paths as aliases for existing probes. `GET /health/ready` also checks migration level,
write mode, DB and object readiness with short deadlines. It returns 503 during startup or
quiescence. Publish metrics on an internal listener. Clients never receive infrastructure
addresses, signing material or private host diagnostics. See [decisions](decisions.md).

### Network route and log boundary

Pin Nalgrove native clients to `https://checklist.nalgrove.home.arpa:8443`.
Docker DNAT publishes the host LAN address on TCP 8443 to the single Checklist TLS
listener at `0.0.0.0:8443`. The firewall admits the home LAN, approved Tailscale
subnet route and Fleet agent bridges. Fleet's private CA signs the exact API DNS SAN.
Keep `checklist.{$DOMAIN}:443` on Fleet's native `prep.caddy` maintenance site.
Local TLS uses configured loopback origins.

| Surface | Route boundary |
|---|---|
| Checklist API | The server enforces the exact **Client** method/path pairs from the [deployment route set](api.md#deployment-route-set), including resources and auth. It checks the exact Host, drops cookies and applies native authority on published ingress. |
| Checklist API, MCP | `POST /mcp` on the native API origin. |
| Checklist web | Stock Fleet Caddy serves `https://checklist-web.nalgrove.home.arpa` with Authelia two-factor and independently staged read-only assets. The ordered auth route allows login redirects on document navigation. Application and SSE auth redirects and 401s become bodyless 401s without `Location`. [Web origins and auth](web-client.md#origins-routing-and-browser-session) |
| Checklist objects | Fleet's [qualified separate origin](objects.md#serving-path) uses `checklist-objects.nalgrove.home.arpa:9443`. It serves `PUT /checklist-managed/staging/<upload-id>/<name>`, `GET /checklist-managed/projects/<encoded-exact-key>` and owner export `GET /checklist-exports/portable/<export-id>/<part-id>`. Each requires its signed method, host, exact locator and current grant at the transfer guard and edge. |

Caddy and the gateway share `checklist-web-ingress` with a stripped-and-replaced
static edge token. The gateway and server share `checklist-web-api`, where the
gateway uses the existing Fleet CA, API SNI and exact API Host to reach the single TLS
listener. Both isolated Docker bridges use `--internal` and verified endpoint
tuples with blocked host access and egress. The server selects browser routes from
verified private socket ingress and Browser authority before native dispatch.
Published ingress returns 403 for a verified Browser token on recognized protected
pairs and 404 for unknown pairs. M3 extends the gateway network policy only with
the [firewall-qualified object ingress](web-client.md#gateway-to-object-ingress).

Browser SSE uses `StreamAuthority`, browser authority wake, immediate gateway
cancellation, bounded queues/writes and stock Caddy streaming. The gateway closes
every stream by 60 seconds so reconnects repeat Authelia. Qualification measures
the residual window through Caddy, TLS and sockets. The browser site closes and
terminates active streams before stop, isolation, upgrade and rollback. A separate
digest-addressed web record binds the exact gateway, static assets, Caddy sites
and native selection. [Stream shutdown](web-client.md#browser-stream-shutdown-and-residual-delivery)
· [Release lifecycle](web-client.md#web-release-and-operator-lifecycle)

Keep `GET /health/ready`, `GET /readyz`, `GET /metrics` and optional operator
jemalloc profiling (`/profiling/jemalloc*`, compiled only under `--features
jemalloc-profiling` and gated off by default at runtime) on the loopback
operator listener (`CL-1020`). Companion services (`checklist-web-gateway`,
`checklist-integration-edge`, `checklist-transfer-edge`) expose bounded,
secret-free Prometheus `/metrics` only on loopback operator listeners (plus
HMAC-authenticated `GET /internal/integration-edge/metrics` on the private
integration bridge) and emit target-filtered structured `tracing` spans with
only safe bounded fields. Browser reader approval, grant updates and revocation use the
root-only [local Unix admin socket](web-client.md#local-reader-operator).
Keep all nontransfer S3 routes internal. The host broker accepts the two
Codex hook calls over its peer-checked Unix socket. It uses a dedicated, authenticated
HTTPS listener on the private host ingress for their server hops. Authorize each
hook request with the verified broker's hook-audience binding and exact enrolled
session/scope. Bind the listener to the operator-approved private network and deny
these paths on the client origin. Without qualified private ingress the hook is
unavailable. Ordinary MCP session pickup retains its existing client API route.
Operator recovery uses its own restricted channel and storage, with no route or
credentials for it at the client API/signer, Caddy or transfer edge. The API can
schedule authorized capture or restore work and read safe receipts. Only the
isolated recovery worker holds the restricted storage credentials.

The API matches exact authority and raw path templates and rejects encoded
aliases. Checklist uses its own verified credentials, protocol headers and
command admission proof. It discards caller-supplied proxy and Authelia identity
headers. The transfer-only path preserves signed S3 authority, path, query and
required headers. Its guard and serving edge enforce bounded downstream writes
against current authority and the absolute deadline.
They share a single durable transfer admission and its buffer charge. Admit up
to 32 transfers across the deployment and 2 per issuer, with at most 2 MiB of
pending output across both hops. Reserve capacity before upstream I/O.
Only the [qualified profile](objects.md#serving-path) can serve transfers.

Caddy, the app, transfer edge and Garage allowlist bounded route labels, status,
duration, byte count and a generated correlation ID. Use fixed operation labels
on S3. Disable raw access logs where those fields cannot be allowlisted. Omit
raw URI, path, filenames, query, internal addresses, request bodies, cookies, credentials,
command admission proof, forwarded-identity headers, signed URL and scope/filter values. Errors,
metrics and upstream traces obey the same rule. Phase 8 probes all allowed and
denied host/method combinations, including operator and private hook paths
refused at the client origin and working on their own ingress. Probe identity-header stripping, refusal of legacy MCP and
synthetic markers in every log hop. [Caddy log filtering](https://caddyserver.com/docs/caddyfile/directives/log)
and [proxy headers](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy#headers)
checked 1 December 2026.

### Object-store client boundary (`aws-sdk-s3` vs `object_store`)

The server intentionally keeps two narrow S3 client roles rather than forcing one library past its boundary:

- **`aws-sdk-s3`** (`checklist-object-operations` backend/signing/maintenance/backup bytes and `checklist-transfer-edge` qualification) owns operations that require explicit SigV4 presigning, exact version/checksum/range headers, streaming maintenance copies, and backup byte reads against Garage.
- **`object_store`** (`checklist-object-operations::Bucket` readiness checks, `checklist-store-media-inspection` bounded range reads, `checklist-store-media-intake`, `checklist-store-project-transfer`, `checklist-store-runtime`, `checklist-server` health/Ring-TLS connector, and `InMemory` test doubles in `checklist-api-registry` / `checklist-difftest`) owns trait-abstracted byte reads, readiness probes, and deterministic in-memory test fixtures without exposing raw AWS SDK types to store crates.

## External issue integrations

The API uses a separate four-connection PostgreSQL pool for integration work. Only `checklist-integration-edge` can decrypt stored provider credentials and make outbound provider requests. The edge enforces host, address and redirect restrictions. `checklist-server` has no internet access. See [integration isolation and deployment](../external-integrations.md#8-security-isolation-and-deployment-boundary).
