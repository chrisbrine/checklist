# Agent Workflow Effort Baseline (CL-631)

Pre-change reproducible baseline for Pass 29 (`CL-631`) measuring real Checklist server + client MCP effort on a representative disposable board.

## Run Environment & Versions

| Field | Value |
| --- | --- |
| Server version | `0.1.0` |
| Client version | `0.1.0` |
| MCP protocol | `2026-07-28` |
| PostgreSQL | `19.0` |
| Build profile | `debug` |
| Git commit | `2808ccecd0886aa40719a081454689ead5fc0d32` |
| Warmup runs | 1 |
| Measured runs | 11 |
| Model time | `0.00 ms` (deterministic synthetic driver; service vs driver overhead separated) |

## Scenario Inputs (Synthetic Disposable Board)

| Dimension | Value |
| --- | --- |
| Projects | 2 (`SYN` primary + `SIB` sibling) |
| Project brief & pins | 1536 B brief, 5 pinned decisions, `agent_rule_changes=allowed` |
| Taxonomy | 5 statuses, 6 tags, 3 epics |
| Tickets (30 total) | 10 Ready, 2 Draft, 4 Active, 4 Review, 2 Blocked, 8 Done |
| Ticket content | 500 B brief, 3 acceptance items/ticket, 40 seeded notes across 10 tickets |
| Prerequisite links | 1 satisfied Done prereq, 1 open blocking prereq |
| Preexisting Triages | 1 unstarted plan (4 members), 1 active Triage (3 members) |
| Synthetic evidence sizes | 328 B staged report attachment, 228 B review evidence report |

## Tool Discovery (Separate from Workflow Calls)

Measured via `tools/list` per role before workflow execution; zero `tools/list` calls are mixed into individual workflow step counts. `HTTP Wire Bytes` is the raw server `/mcp` response; `Client Tools Bytes` is the post-augmentation `tools` array returned by `checklist-client` (which expands write/asset schemas locally).

| Role | Tools | Deprecated-Field Tools (Fields) | HTTP Wire Bytes | Client Tools Bytes | Description Bytes | Schema Bytes | Service p50 / p95 (ms) | Client p50 / p95 (ms) | Driver p50 (ms) | Model (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `worker` | 153 | 41 (69) | 182852 | 198076 | 85413 | 114978 | 84.47 / 92.31 | 93.71 / 101.86 | 9.54 | 0.00 |
| `coordinator` | 154 | 41 (69) | 184714 | 200079 | 86631 | 116207 | 61.19 / 64.76 | 68.12 / 72.34 | 7.09 | 0.00 |
| `reviewer` | 55 | 26 (47) | 90096 | 93921 | 38605 | 59124 | 55.23 / 64.06 | 99.15 / 103.81 | 45.15 | 0.00 |

## Workflow Totals (Individual Responses Only)

| Workflow | Group | Role | MCP Calls | HTTP Reqs | Retries | Req Bytes | Wire Resp Bytes | Structured Bytes | Wire/Struct | Service p50 / p95 (ms) | Client p50 / p95 (ms) | Driver p50 (ms) | Model (ms) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean` | `pickup` | `worker` | 6 | 7 | 0 | 2282 | 334788 | 160061 | 2.09x | 222.74 / 234.80 | 406.40 / 417.17 | 182.48 | 0.00 |
| `pickup_conflict_retry` | `pickup` | `worker` | 3 | 5 | 1 | 1584 | 44918 | 21054 | 2.13x | 186.75 / 189.73 | 234.52 / 240.40 | 49.32 | 0.00 |
| `resume_worker` | `resume` | `worker` | 5 | 7 | 0 | 2309 | 165640 | 78348 | 2.11x | 359.32 / 413.70 | 540.07 / 594.35 | 181.26 | 0.00 |
| `resume_coordinator` | `resume` | `coordinator` | 4 | 5 | 0 | 1571 | 26840 | 12530 | 2.14x | 122.19 / 140.90 | 130.00 / 149.42 | 7.81 | 0.00 |
| `ticket_creation` | `ticket_creation` | `coordinator` | 4 | 6 | 0 | 2439 | 23018 | 10670 | 2.16x | 85.00 / 88.43 | 91.45 / 96.48 | 6.91 | 0.00 |
| `message_and_reply` | `message_and_reply` | `coordinator+worker` | 8 | 13 | 0 | 4229 | 166840 | 78528 | 2.12x | 248.74 / 291.58 | 308.14 / 354.57 | 59.92 | 0.00 |
| `triage_planning` | `triage_planning` | `coordinator` | 10 | 19 | 0 | 6126 | 95576 | 44391 | 2.15x | 442.74 / 526.19 | 508.43 / 598.71 | 65.70 | 0.00 |
| `submission` | `submission` | `worker` | 4 | 10 | 0 | 4088 | 76923 | 36462 | 2.11x | 455.69 / 468.29 | 764.43 / 778.09 | 307.31 | 0.00 |
| `review` | `review` | `reviewer` | 7 | 10 | 0 | 8099 | 127688 | 61001 | 2.09x | 544.99 / 629.54 | 774.06 / 857.25 | 225.99 | 0.00 |

## Largest Cost Steps by Role

### Role: `worker` (Discovery: 153 tools, 182852 B; Workflow totals: 21 MCP calls, 34 HTTP reqs, 1 retries, 772216 B wire / 366911 B structured)

**Top steps by serialized wire bytes:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `pickup_clean` | `task_list` | `task_list` | 1 | 1 | 0 | 174991 | 84448 | 52.59 | 97.86 |
| 2 | `message_and_reply` | `worker_session_inbox` | `session_inbox` | 1 | 1 | 0 | 124911 | 59483 | 23.15 | 67.68 |
| 3 | `pickup_clean` | `session_inbox` | `session_inbox` | 1 | 1 | 0 | 81186 | 38662 | 23.50 | 68.89 |
| 4 | `resume_worker` | `session_inbox` | `session_inbox` | 1 | 1 | 0 | 81186 | 38662 | 23.72 | 68.00 |
| 5 | `resume_worker` | `task_context_full` | `task_context` | 1 | 1 | 0 | 36416 | 17320 | 56.00 | 100.55 |

**Top steps by median service latency:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `submission` | `attachment_add` | `attachment_add` | 1 | 2 | 0 | 11556 | 5289 | 193.40 | 197.22 |
| 2 | `resume_worker` | `service_info` | `service_info` | 1 | 1 | 0 | 11590 | 5365 | 113.33 | 115.82 |
| 3 | `submission` | `stage_report_upload` | `upload_reserve+transfer_put` | 0 | 3 | 0 | 1211 | 998 | 110.19 | 321.19 |
| 4 | `pickup_conflict_retry` | `work_claim_retry` | `work_claim` | 1 | 2 | 0 | 15960 | 7404 | 108.09 | 112.32 |
| 5 | `resume_worker` | `work_takeover` | `work_takeover` | 1 | 2 | 0 | 16674 | 7749 | 88.58 | 132.97 |

**Top steps by HTTP request count:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `submission` | `stage_report_upload` | `upload_reserve+transfer_put` | 0 | 3 | 0 | 1211 | 998 | 110.19 | 321.19 |
| 2 | `resume_worker` | `work_checkpoint` | `work_checkpoint` | 1 | 2 | 0 | 19774 | 9252 | 80.07 | 125.15 |
| 3 | `submission` | `work_checkpoint` | `work_checkpoint` | 1 | 2 | 0 | 19360 | 9051 | 32.97 | 76.77 |
| 4 | `resume_worker` | `work_takeover` | `work_takeover` | 1 | 2 | 0 | 16674 | 7749 | 88.58 | 132.97 |
| 5 | `pickup_clean` | `work_claim` | `work_claim` | 1 | 2 | 0 | 15978 | 7413 | 60.42 | 64.12 |

### Role: `coordinator` (Discovery: 154 tools, 184714 B; Workflow totals: 23 MCP calls, 38 HTTP reqs, 0 retries, 162327 B wire / 75133 B structured)

**Top steps by serialized wire bytes:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `triage_planning` | `batch_claim` | `batch_claim` | 1 | 2 | 0 | 19651 | 9180 | 102.56 | 147.18 |
| 2 | `resume_coordinator` | `triage_list` | `triage_list` | 1 | 1 | 0 | 15968 | 7563 | 21.82 | 23.61 |
| 3 | `triage_planning` | `triage_list` | `triage_list` | 1 | 1 | 0 | 15541 | 7359 | 17.65 | 19.74 |
| 4 | `triage_planning` | `triage_orchestrate_checkpoint` | `triage_orchestrate` | 1 | 2 | 0 | 11455 | 5352 | 49.26 | 53.30 |
| 5 | `triage_planning` | `batch_prepare` | `batch_prepare` | 1 | 2 | 0 | 11145 | 5160 | 107.01 | 110.87 |

**Top steps by median service latency:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `triage_planning` | `batch_prepare` | `batch_prepare` | 1 | 2 | 0 | 11145 | 5160 | 107.01 | 110.87 |
| 2 | `triage_planning` | `batch_claim` | `batch_claim` | 1 | 2 | 0 | 19651 | 9180 | 102.56 | 147.18 |
| 3 | `resume_coordinator` | `triage_orchestrate_checkpoint` | `triage_orchestrate` | 1 | 2 | 0 | 8564 | 3974 | 64.83 | 67.44 |
| 4 | `triage_planning` | `triage_orchestrate_checkpoint` | `triage_orchestrate` | 1 | 2 | 0 | 11455 | 5352 | 49.26 | 53.30 |
| 5 | `triage_planning` | `triage_orchestrate_start` | `triage_orchestrate` | 1 | 2 | 0 | 8715 | 4048 | 46.24 | 48.80 |

**Top steps by HTTP request count:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `triage_planning` | `batch_claim` | `batch_claim` | 1 | 2 | 0 | 19651 | 9180 | 102.56 | 147.18 |
| 2 | `triage_planning` | `triage_orchestrate_checkpoint` | `triage_orchestrate` | 1 | 2 | 0 | 11455 | 5352 | 49.26 | 53.30 |
| 3 | `triage_planning` | `batch_prepare` | `batch_prepare` | 1 | 2 | 0 | 11145 | 5160 | 107.01 | 110.87 |
| 4 | `triage_planning` | `triage_orchestrate_finish` | `triage_orchestrate` | 1 | 2 | 0 | 10725 | 5001 | 24.25 | 26.72 |
| 5 | `triage_planning` | `triage_orchestrate_start` | `triage_orchestrate` | 1 | 2 | 0 | 8715 | 4048 | 46.24 | 48.80 |

### Role: `reviewer` (Discovery: 55 tools, 90096 B; Workflow totals: 7 MCP calls, 10 HTTP reqs, 0 retries, 127688 B wire / 61001 B structured)

**Top steps by serialized wire bytes:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `review` | `review_prepare` | `review_prepare` | 1 | 1 | 0 | 25996 | 12461 | 35.25 | 79.02 |
| 2 | `review` | `task_context_post_claim` | `task_context` | 1 | 1 | 0 | 24416 | 11715 | 35.31 | 79.50 |
| 3 | `review` | `review_context` | `review_context` | 1 | 1 | 0 | 23912 | 11468 | 38.66 | 82.57 |
| 4 | `review` | `task_context_pre_claim` | `task_context` | 1 | 1 | 0 | 23162 | 11116 | 40.36 | 83.51 |
| 5 | `review` | `review_record_pass` | `review_record` | 1 | 2 | 0 | 22568 | 10806 | 89.26 | 133.49 |

**Top steps by median service latency:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `review` | `review_evidence_add` | `review_evidence_add` | 1 | 2 | 0 | 1216 | 471 | 263.70 | 267.14 |
| 2 | `review` | `review_record_pass` | `review_record` | 1 | 2 | 0 | 22568 | 10806 | 89.26 | 133.49 |
| 3 | `review` | `task_context_pre_claim` | `task_context` | 1 | 1 | 0 | 23162 | 11116 | 40.36 | 83.51 |
| 4 | `review` | `review_context` | `review_context` | 1 | 1 | 0 | 23912 | 11468 | 38.66 | 82.57 |
| 5 | `review` | `work_claim_review` | `work_claim` | 1 | 2 | 0 | 6418 | 2964 | 37.12 | 40.55 |

**Top steps by HTTP request count:**

| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `review` | `review_record_pass` | `review_record` | 1 | 2 | 0 | 22568 | 10806 | 89.26 | 133.49 |
| 2 | `review` | `work_claim_review` | `work_claim` | 1 | 2 | 0 | 6418 | 2964 | 37.12 | 40.55 |
| 3 | `review` | `review_evidence_add` | `review_evidence_add` | 1 | 2 | 0 | 1216 | 471 | 263.70 | 267.14 |
| 4 | `review` | `review_prepare` | `review_prepare` | 1 | 1 | 0 | 25996 | 12461 | 35.25 | 79.02 |
| 5 | `review` | `task_context_post_claim` | `task_context` | 1 | 1 | 0 | 24416 | 11715 | 35.31 | 79.50 |

## Per-Step Breakdown

### `pickup_clean` (`pickup`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `service_info` | `worker` | `service_info` | 1 | 1/0/0/0 | 0 | 0 | 283 | 11590 | 5365 | 18.15 / 21.17 | 19.92 / 23.00 |
| `project_list` | `worker` | `project_list` | 1 | 1/0/0/0 | 0 | 0 | 283 | 22642 | 10677 | 27.69 / 30.00 | 70.45 / 74.03 |
| `session_inbox` | `worker` | `session_inbox` | 1 | 1/0/0/0 | 0 | 0 | 335 | 81186 | 38662 | 23.50 / 28.31 | 68.89 / 73.98 |
| `task_list` | `worker` | `task_list` | 1 | 1/0/0/0 | 0 | 0 | 332 | 174991 | 84448 | 52.59 / 57.17 | 97.86 / 103.50 |
| `task_context_summary` | `worker` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 409 | 28401 | 13496 | 39.62 / 48.63 | 84.19 / 92.35 |
| `work_claim` | `worker` | `work_claim` | 1 | 1/1/0/0 | 0 | 0 | 640 | 15978 | 7413 | 60.42 / 65.25 | 64.12 / 69.02 |

### `pickup_conflict_retry` (`pickup`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `work_claim_stale_conflict` | `worker` | `work_claim` | 1 | 1/1/0/0 | 0 | 1 | 535 | 554 | 152 | 32.42 / 35.80 | 34.35 / 38.06 |
| `task_context_refresh` | `worker` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 409 | 28404 | 13498 | 43.84 / 47.50 | 87.64 / 91.80 |
| `work_claim_retry` | `worker` | `work_claim` | 1 | 1/1/0/0 | 0 | 0 | 640 | 15960 | 7404 | 108.09 / 110.57 | 112.32 / 114.20 |

### `resume_worker` (`resume`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `service_info` | `worker` | `service_info` | 1 | 1/0/0/0 | 0 | 0 | 283 | 11590 | 5365 | 113.33 / 115.90 | 115.82 / 118.27 |
| `session_inbox` | `worker` | `session_inbox` | 1 | 1/0/0/0 | 0 | 0 | 335 | 81186 | 38662 | 23.72 / 28.30 | 68.00 / 74.23 |
| `task_context_full` | `worker` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 405 | 36416 | 17320 | 56.00 / 60.79 | 100.55 / 104.79 |
| `work_takeover` | `worker` | `work_takeover` | 1 | 1/1/0/0 | 0 | 0 | 609 | 16674 | 7749 | 88.58 / 110.26 | 132.97 / 155.21 |
| `work_checkpoint` | `worker` | `work_checkpoint` | 1 | 1/1/0/0 | 0 | 0 | 677 | 19774 | 9252 | 80.07 / 108.05 | 125.15 / 152.90 |

### `resume_coordinator` (`resume`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `service_info` | `coordinator` | `service_info` | 1 | 1/0/0/0 | 0 | 0 | 283 | 2042 | 919 | 21.99 / 29.46 | 24.20 / 31.50 |
| `triage_list` | `coordinator` | `triage_list` | 1 | 1/0/0/0 | 0 | 0 | 333 | 15968 | 7563 | 21.82 / 25.81 | 23.61 / 27.99 |
| `triage_orchestrate_checkpoint` | `coordinator` | `triage_orchestrate` | 1 | 1/1/0/0 | 0 | 0 | 620 | 8564 | 3974 | 64.83 / 70.73 | 67.44 / 73.49 |
| `session_inbox` | `coordinator` | `session_inbox` | 1 | 1/0/0/0 | 0 | 0 | 335 | 266 | 74 | 14.20 / 15.31 | 15.25 / 17.07 |

### `ticket_creation` (`ticket_creation`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `epic_list` | `coordinator` | `epic_list` | 1 | 1/0/0/0 | 0 | 0 | 331 | 10798 | 5124 | 17.00 / 19.38 | 18.50 / 21.06 |
| `taxonomy_get` | `coordinator` | `taxonomy_get` | 1 | 1/0/0/0 | 0 | 0 | 334 | 4828 | 2212 | 14.75 / 17.39 | 16.23 / 18.35 |
| `task_create_draft` | `coordinator` | `task_create` | 1 | 1/1/0/0 | 0 | 0 | 577 | 2662 | 1149 | 29.45 / 32.29 | 30.97 / 34.34 |
| `task_edit_ready` | `coordinator` | `task_edit` | 1 | 1/1/0/0 | 0 | 0 | 1197 | 4730 | 2185 | 24.09 / 25.99 | 26.10 / 28.71 |

### `message_and_reply` (`message_and_reply`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `message_mentions_prepare` | `coordinator` | `message_mentions_prepare` | 1 | 1/1/0/0 | 0 | 0 | 610 | 2197 | 930 | 25.74 / 31.95 | 28.00 / 35.18 |
| `message_send_note` | `coordinator` | `message_send` | 1 | 1/1/0/0 | 0 | 0 | 682 | 3851 | 1726 | 31.23 / 36.19 | 33.88 / 38.83 |
| `worker_session_inbox` | `worker` | `session_inbox` | 1 | 1/0/0/0 | 0 | 0 | 336 | 124911 | 59483 | 23.15 / 26.98 | 67.68 / 72.27 |
| `worker_message_ack` | `worker` | `message_ack` | 1 | 1/1/0/0 | 0 | 0 | 539 | 11786 | 5403 | 56.37 / 77.13 | 59.37 / 80.42 |
| `worker_message_reply` | `worker` | `message_send` | 1 | 1/1/0/0 | 0 | 0 | 740 | 13250 | 6100 | 61.62 / 77.62 | 65.35 / 82.12 |
| `message_delivery_list` | `coordinator` | `message_delivery_list` | 1 | 1/0/0/0 | 0 | 0 | 445 | 3661 | 1622 | 12.72 / 14.03 | 13.79 / 15.50 |
| `coord_session_inbox` | `coordinator` | `session_inbox` | 1 | 1/0/0/0 | 0 | 0 | 336 | 5361 | 2504 | 13.26 / 15.33 | 14.53 / 16.65 |
| `coord_message_ack` | `coordinator` | `message_ack` | 1 | 1/1/0/0 | 0 | 0 | 541 | 1823 | 760 | 25.26 / 27.83 | 27.18 / 29.48 |

### `triage_planning` (`triage_planning`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `triage_list` | `coordinator` | `triage_list` | 1 | 1/0/0/0 | 0 | 0 | 334 | 15541 | 7359 | 17.65 / 21.18 | 19.74 / 23.05 |
| `triage_create` | `coordinator` | `triage_create` | 1 | 1/1/0/0 | 0 | 0 | 570 | 2141 | 902 | 24.26 / 27.30 | 25.91 / 29.63 |
| `group_membership_add_1` | `coordinator` | `group_membership` | 1 | 1/1/0/0 | 0 | 0 | 622 | 3855 | 1723 | 23.80 / 35.01 | 25.60 / 38.32 |
| `group_membership_add_2` | `coordinator` | `group_membership` | 1 | 1/1/0/0 | 0 | 0 | 622 | 5401 | 2463 | 23.09 / 30.60 | 24.98 / 33.17 |
| `group_membership_add_3` | `coordinator` | `group_membership` | 1 | 1/1/0/0 | 0 | 0 | 622 | 6947 | 3203 | 24.09 / 36.47 | 26.26 / 38.64 |
| `triage_orchestrate_start` | `coordinator` | `triage_orchestrate` | 1 | 1/1/0/0 | 0 | 0 | 610 | 8715 | 4048 | 46.24 / 52.95 | 48.80 / 56.13 |
| `batch_prepare` | `coordinator` | `batch_prepare` | 1 | 1/1/0/0 | 0 | 0 | 794 | 11145 | 5160 | 107.01 / 150.68 | 110.87 / 153.99 |
| `batch_claim` | `coordinator` | `batch_claim` | 1 | 1/1/0/0 | 0 | 0 | 694 | 19651 | 9180 | 102.56 / 118.41 | 147.18 / 163.50 |
| `triage_orchestrate_checkpoint` | `coordinator` | `triage_orchestrate` | 1 | 1/1/0/0 | 0 | 0 | 641 | 11455 | 5352 | 49.26 / 52.16 | 53.30 / 56.28 |
| `triage_orchestrate_finish` | `coordinator` | `triage_orchestrate` | 1 | 1/1/0/0 | 0 | 0 | 617 | 10725 | 5001 | 24.25 / 32.95 | 26.72 / 34.80 |

### `submission` (`submission`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `work_checkpoint` | `worker` | `work_checkpoint` | 1 | 1/1/0/0 | 0 | 0 | 699 | 19360 | 9051 | 32.97 / 37.18 | 76.77 / 80.15 |
| `task_context_summary` | `worker` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 409 | 31244 | 14860 | 42.58 / 50.51 | 87.60 / 94.63 |
| `stage_report_upload` | `worker` | `upload_reserve+transfer_put` | 0 | 0/1/1/1 | 0 | 0 | 515 | 1211 | 998 | 110.19 / 117.04 | 321.19 / 336.57 |
| `attachment_add` | `worker` | `attachment_add` | 1 | 1/1/0/0 | 0 | 0 | 704 | 11556 | 5289 | 193.40 / 205.61 | 197.22 / 210.46 |
| `work_submit` | `worker` | `work_submit` | 1 | 1/1/0/0 | 0 | 0 | 1761 | 13552 | 6264 | 70.62 / 77.67 | 73.18 / 81.09 |

### `review` (`review`)

| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `review_prepare` | `reviewer` | `review_prepare` | 1 | 1/0/0/0 | 0 | 0 | 539 | 25996 | 12461 | 35.25 / 38.48 | 79.02 / 82.33 |
| `task_context_pre_claim` | `reviewer` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 408 | 23162 | 11116 | 40.36 / 46.42 | 83.51 / 91.68 |
| `work_claim_review` | `reviewer` | `work_claim` | 1 | 1/1/0/0 | 0 | 0 | 791 | 6418 | 2964 | 37.12 / 82.80 | 40.55 / 86.80 |
| `task_context_post_claim` | `reviewer` | `task_context` | 1 | 1/0/0/0 | 0 | 0 | 408 | 24416 | 11715 | 35.31 / 40.53 | 79.50 / 83.67 |
| `review_context` | `reviewer` | `review_context` | 1 | 1/0/0/0 | 0 | 0 | 520 | 23912 | 11468 | 38.66 / 47.35 | 82.57 / 90.45 |
| `review_evidence_add` | `reviewer` | `review_evidence_add` | 1 | 1/1/0/0 | 0 | 0 | 894 | 1216 | 471 | 263.70 / 297.30 | 267.14 / 300.45 |
| `review_record_pass` | `reviewer` | `review_record` | 1 | 1/1/0/0 | 0 | 0 | 4539 | 22568 | 10806 | 89.26 / 95.80 | 133.49 / 140.18 |

## Reproduction

Run against any disposable loopback PostgreSQL 19 instance (no Garage or Docker required):

```sh
CHECKLIST_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<port>/postgres" \
  CHECKLIST_EFFORT_OUT_DIR=docs/server \
  CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \
  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \
    --test workflow_effort generate_workflow_effort_baseline -- --ignored --nocapture
```
