# Agent Workflow Effort Comparison (CL-666 vs CL-631 Baseline)

Before-and-after reproducible comparison on the identical 30-ticket disposable board.

## Run Environment, Pinned Inputs & Host Versions

| Field | Baseline (`CL-631`) | Post-Overhaul (`CL-666`) |
| --- | --- | --- |
| Git commit | `2808ccecd0886aa40719a081454689ead5fc0d32` | `748cc23f6decc2dbc9d0ea11c75bd2d336c75ce2` |
| Server / Client | `0.1.0` / `0.1.0` | `0.1.0` / `0.1.0` |
| MCP protocol | `2026-07-28` | `2026-07-28` |
| PostgreSQL | `19.0` | `19.0` |
| Build profile | `debug` | `debug` |
| Sample counts | 1 warmup + 11 measured | 1 warmup + 11 measured |
| Model time | `0.00 ms` (deterministic driver) | `0.00 ms` (deterministic driver) |
| Disposable board | 2 projects (`SYN`+`SIB`), 30 tickets, 40 notes | Identical `TemplateBoard` fixture |

## Tool Discovery by Role (`tools/list`, Separate from Workflows)

| Role | Tools | Deprecated | HTTP Wire Bytes (Delta) | Client Tools Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `worker` | 153 -> 167 | 69 -> 0 | 182852 -> 184774 (+1.1%) | 198076 -> 193604 (-2.3%) | 84.47/92.31 -> 47.94/128.49 | 93.71/101.86 -> 59.35/139.85 |
| `coordinator` | 154 -> 168 | 69 -> 0 | 184714 -> 186634 (+1.0%) | 200079 -> 195544 (-2.3%) | 61.19/64.76 -> 33.47/44.55 | 68.12/72.34 -> 40.66/57.41 |
| `reviewer` | 55 -> 69 | 47 -> 0 | 90096 -> 101986 (+13.2%) | 93921 -> 104263 (+11.0%) | 55.23/64.06 -> 29.82/42.22 | 99.15/103.81 -> 73.96/86.54 |

## Legacy-Compatible Workflows (Exact CL-631 Call Sequences)

Identical 9 baseline tool sequences on the same 30-ticket board.

| Workflow | Role | MCP Calls (Delta) | Retries | Wire Resp Bytes (Delta) | Struct Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean` | `worker` | 6 -> 6 (+0.0%) | 0 -> 0 | 334788 -> 217856 (-34.9%) | 160061 -> 103276 (-35.5%) | 222.74/234.80 -> 196.96/210.02 | 406.40/417.17 -> 464.07/477.11 |
| `pickup_conflict_retry` | `worker` | 3 -> 3 (+0.0%) | 1 -> 1 | 44918 -> 67496 (+50.3%) | 21054 -> 31951 (+51.8%) | 186.75/189.73 -> 106.83/129.95 | 234.52/240.40 -> 199.93/226.46 |
| `resume_worker` | `worker` | 5 -> 5 (+0.0%) | 0 -> 0 | 165640 -> 215548 (+30.1%) | 78348 -> 102404 (+30.7%) | 359.32/413.70 -> 559.25/630.34 | 540.07/594.35 -> 783.90/858.91 |
| `resume_coordinator` | `coordinator` | 4 -> 4 (+0.0%) | 0 -> 0 | 26840 -> 15612 (-41.8%) | 12530 -> 7158 (-42.9%) | 122.19/140.90 -> 131.01/149.74 | 130.00/149.42 -> 139.34/159.93 |
| `ticket_creation` | `coordinator` | 4 -> 4 (+0.0%) | 0 -> 0 | 23018 -> 26342 (+14.4%) | 10670 -> 12253 (+14.8%) | 85.00/88.43 -> 96.05/112.48 | 91.45/96.48 -> 105.15/122.42 |
| `message_and_reply` | `coordinator+worker` | 8 -> 8 (+0.0%) | 0 -> 0 | 166840 -> 190370 (+14.1%) | 78528 -> 89877 (+14.5%) | 248.74/291.58 -> 248.99/278.30 | 308.14/354.57 -> 394.37/429.71 |
| `triage_planning` | `coordinator` | 10 -> 10 (+0.0%) | 0 -> 0 | 95576 -> 99224 (+3.8%) | 44391 -> 46121 (+3.9%) | 442.74/526.19 -> 385.69/472.92 | 508.43/598.71 -> 455.25/542.38 |
| `submission` | `worker` | 4 -> 4 (+0.0%) | 0 -> 0 | 76923 -> 113271 (+47.3%) | 36462 -> 54048 (+48.2%) | 455.69/468.29 -> 625.43/664.24 | 764.43/778.09 -> 1029.92/1088.08 |
| `review` | `reviewer` | 7 -> 7 (+0.0%) | 0 -> 0 | 127688 -> 149994 (+17.5%) | 61001 -> 71695 (+17.5%) | 544.99/629.54 -> 755.42/812.67 | 774.06/857.25 -> 980.00/1040.88 |

## Post-Overhaul Streamlined Workflows (`v2`) vs CL-631 Baseline

Same user goals with Pass 30-35 tools.

| Workflow | Role | MCP Calls (Delta) | Retries | Wire Resp Bytes (Delta) | Struct Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean_v2` vs `pickup_clean` | `worker` | 6 -> 2 (-66.7%) | 0 -> 0 | 334788 -> 93919 (-71.9%) | 160061 -> 44427 (-72.2%) | 222.74/234.80 -> 133.51/234.52 | 406.40/417.17 -> 222.98/329.95 |
| `pickup_conflict_retry_v2` vs `pickup_conflict_retry` | `worker` | 3 -> 3 (+0.0%) | 1 -> 1 | 44918 -> 56493 (+25.8%) | 21054 -> 26611 (+26.4%) | 186.75/189.73 -> 98.02/130.14 | 234.52/240.40 -> 190.44/222.73 |
| `resume_worker_v2` vs `resume_worker` | `worker` | 5 -> 4 (-20.0%) | 0 -> 0 | 165640 -> 135239 (-18.4%) | 78348 -> 64018 (-18.3%) | 359.32/413.70 -> 509.23/723.87 | 540.07/594.35 -> 649.84/867.55 |
| `resume_coordinator_v2` vs `resume_coordinator` | `coordinator` | 4 -> 2 (-50.0%) | 0 -> 0 | 26840 -> 24828 (-7.5%) | 12530 -> 11698 (-6.6%) | 122.19/140.90 -> 76.12/136.23 | 130.00/149.42 -> 80.62/143.47 |
| `ticket_creation_v2` vs `ticket_creation` | `coordinator` | 4 -> 1 (-75.0%) | 0 -> 0 | 23018 -> 6700 (-70.9%) | 10670 -> 3121 (-70.7%) | 85.00/88.43 -> 42.16/47.81 | 91.45/96.48 -> 45.23/52.70 |
| `message_and_reply_v2` vs `message_and_reply` | `coordinator+worker` | 8 -> 7 (-12.5%) | 0 -> 0 | 166840 -> 93771 (-43.8%) | 78528 -> 44058 (-43.9%) | 248.74/291.58 -> 206.35/220.54 | 308.14/354.57 -> 348.78/363.96 |
| `triage_planning_v2` vs `triage_planning` | `coordinator` | 10 -> 9 (-10.0%) | 0 -> 0 | 95576 -> 112413 (+17.6%) | 44391 -> 52633 (+18.6%) | 442.74/526.19 -> 354.87/878.33 | 508.43/598.71 -> 460.96/999.14 |
| `submission_v2` vs `submission` | `worker` | 4 -> 5 (+25.0%) | 0 -> 0 | 76923 -> 113205 (+47.2%) | 36462 -> 53819 (+47.6%) | 455.69/468.29 -> 763.30/908.46 | 764.43/778.09 -> 1185.06/1460.42 |
| `review_v2` vs `review` | `reviewer` | 7 -> 6 (-14.3%) | 0 -> 0 | 127688 -> 78818 (-38.3%) | 61001 -> 37445 (-38.6%) | 544.99/629.54 -> 680.37/810.66 | 774.06/857.25 -> 781.21/908.54 |

## Correctness & Usefulness Alongside Speed (AC 2)

| Check | Observed | Requirement |
| --- | --- | --- |
| Lost owner directions (`resume_worker_v2`) | `0` | `0` (`work_resume` -> `work_checkpoint` -> `message_ack(addressed)`) |
| Duplicate effects (`message_and_reply_v2`, `triage_planning_v2`) | `0` | `0` (exact replay yields 1 delivery; bulk assign yields exact 3 members) |
| Stale conflict prevented (`pickup_conflict_retry_v2`) | `true` | `true` (`REVISION_CONFLICT` refused before `work_resume` recovery) |
| Preflight mutated state (`work_validate`) | `false` | `false` (`work_validate` read-only on submit and review) |
| Independent review reached Done (`review_v2`) | `true` | `true` (`verdict=pass`, `completion.completed=true`) |
| All workflow steps succeeded | `true` | `true` |

## Measurements That Cannot Be Directly Compared

- **Streamlined (`v2`) vs baseline tool paths:** `v2` workflows achieve the same goals with Pass 30-35 tools; per-tool regressions are isolated in the Legacy-Compatible table.
- **`ticket_creation_v2` vs `ticket_creation`:** `ticket_creation_v2` measures 1-call Ready creation assuming the Epic ID is already known from startup context, whereas `ticket_creation` also ran `epic_list` + `taxonomy_get`.
- **`resume_worker_v2` vs `resume_worker`:** `resume_worker_v2` additionally injects a signed owner direction and closes it via `message_ack(stage=addressed, response_ref)`.
- **`submission_v2` vs `submission`:** `submission_v2` intentionally adds read-only `work_validate` before `work_submit` (+1 MCP call) to prevent invalid mutations.
- **Zero model time (`model_ms = 0.00`) & debug profile:** Measures HTTPS MCP + PostgreSQL 19 + ObjectStack overhead without LLM inference or release-build SLAs.

## Regression Investigation

| Scope | Subject | Metric | Before | After | Delta | Investigation |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `discovery` | `worker` | `tool_count` | 153.00 | 167.00 | +9.2% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `worker` | `response_wire_bytes` | 182852.00 | 184774.00 | +1.1% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `discovery` | `coordinator` | `tool_count` | 154.00 | 168.00 | +9.1% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `coordinator` | `response_wire_bytes` | 184714.00 | 186634.00 | +1.0% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `discovery` | `reviewer` | `tool_count` | 55.00 | 69.00 | +25.5% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `reviewer` | `response_wire_bytes` | 90096.00 | 101986.00 | +13.2% | Adding 14 new tools (+25.5%) onto reviewer's smaller 55-tool catalog exceeded CL-638's 47-field cleanup; reviewer discovery service p50 still dropped. |
| `legacy_compatible` | `pickup_conflict_retry` | `response_wire_bytes` | 44918.00 | 67496.00 | +50.3% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `resume_worker` | `response_wire_bytes` | 165640.00 | 215548.00 | +30.1% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `resume_worker` | `service_p50_ms` | 359.32 | 559.25 | +55.6% | Per-reply AEAD sealing for 8 _checklist.pending_notes pointers (CL-650), changes_since_prior scanning (CL-644), and addressed-direction evidence checks in debug build. |
| `legacy_compatible` | `ticket_creation` | `response_wire_bytes` | 23018.00 | 26342.00 | +14.4% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `ticket_creation` | `service_p50_ms` | 85.00 | 96.05 | +13.0% | Pass 34-35 atomic task_create validation/reconciliation and permission checks on the legacy 4-call sequence in debug build. |
| `legacy_compatible` | `message_and_reply` | `response_wire_bytes` | 166840.00 | 190370.00 | +14.1% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `triage_planning` | `response_wire_bytes` | 95576.00 | 99224.00 | +3.8% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `submission` | `response_wire_bytes` | 76923.00 | 113271.00 | +47.3% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `submission` | `service_p50_ms` | 455.69 | 625.43 | +37.2% | attachment_add stalled-PUT verification/recovery checks (CL-571/CL-573) plus work_submit_prepare and work_validate preflight in submission_v2 (debug build). |
| `legacy_compatible` | `review` | `response_wire_bytes` | 127688.00 | 149994.00 | +17.5% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `review` | `service_p50_ms` | 544.99 | 755.42 | +38.6% | Pass 34-35 review contract/evidence checks and closeout/reconciliation assembly (plus read-only work_validate preflight in review_v2) in debug build. |
| `post_overhaul` | `pickup_conflict_retry_v2` | `response_wire_bytes` | 44918.00 | 56493.00 | +25.8% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `post_overhaul` | `resume_worker_v2` | `service_p50_ms` | 359.32 | 509.23 | +41.7% | Per-reply AEAD sealing for 8 _checklist.pending_notes pointers (CL-650), changes_since_prior scanning (CL-644), and addressed-direction evidence checks in debug build. |
| `post_overhaul` | `triage_planning_v2` | `response_wire_bytes` | 95576.00 | 112413.00 | +17.6% | Atomic task_bulk_edit audit rows + triage_overview + Pass 35 reconciliation blocks (+1.5 KB/write) add ~17 KB while cutting calls (-10.0%) and lowering service p50. |
| `post_overhaul` | `submission_v2` | `mcp_calls` | 4.00 | 5.00 | +25.0% | Intentionally adds read-only work_validate preflight before work_submit (+1 call) to catch missing proof or blockers before mutating state. |
| `post_overhaul` | `submission_v2` | `response_wire_bytes` | 76923.00 | 113205.00 | +47.2% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `post_overhaul` | `submission_v2` | `service_p50_ms` | 455.69 | 763.30 | +67.5% | attachment_add stalled-PUT verification/recovery checks (CL-571/CL-573) plus work_submit_prepare and work_validate preflight in submission_v2 (debug build). |
| `post_overhaul` | `review_v2` | `service_p50_ms` | 544.99 | 680.37 | +24.8% | Pass 34-35 review contract/evidence checks and closeout/reconciliation assembly (plus read-only work_validate preflight in review_v2) in debug build. |

## Agreed Budget Guards (`workflow_effort_compare`)

Enforced by non-ignored `workflow_effort_budget_guards_single_run` (skips when `CHECKLIST_TEST_DATABASE_URL` is unset).

| Role | Max Tools | Max Deprecated | Max Wire Bytes | Max Client Tools Bytes | Measured Wire Bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| `worker` | 175 | 0 | 195000 | 205000 | 184774 |
| `coordinator` | 176 | 0 | 197000 | 207000 | 186634 |
| `reviewer` | 75 | 0 | 112000 | 115000 | 101986 |

| Workflow (`v2`) | Max MCP Calls | Max Retries | Max Wire Bytes | Max Service p50 (ms) | Measured Wire / p50 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean_v2` | 2 | 0 | 112000 | 450 | 93919 / 133.51 |
| `pickup_conflict_retry_v2` | 3 | 1 | 70000 | 400 | 56493 / 98.02 |
| `resume_worker_v2` | 4 | 0 | 149000 | 1100 | 135239 / 509.23 |
| `resume_coordinator_v2` | 2 | 0 | 28000 | 350 | 24828 / 76.12 |
| `ticket_creation_v2` | 1 | 0 | 10000 | 250 | 6700 / 42.16 |
| `message_and_reply_v2` | 7 | 0 | 112000 | 700 | 93771 / 206.35 |
| `triage_planning_v2` | 9 | 0 | 130000 | 950 | 112413 / 354.87 |
| `submission_v2` | 5 | 0 | 135000 | 1800 | 113205 / 763.30 |
| `review_v2` | 6 | 0 | 95000 | 1600 | 78818 / 680.37 |

## Unresolved Limitations

- **No live LLM or provider inference observed:** `model_ms` is `0.00 ms`; token savings are inferred from serialized MCP payload bytes, not observed provider billing or reasoning turns.
- **No live T3 container wake or macOS Secure Enclave app turn in this benchmark:** Host delivery and native Mac routes are qualified separately (`pass36_host_delivery`, `CL-664`).
- **Per-reply `_checklist.pending_notes` pointers (CL-650, compacted by CL-735):** When a worker holds unread notes, `_checklist.pending_notes` (up to 8 items) carries one ~212 B AEAD `notification_ref` per item in both `content[0].text` and `structuredContent`; `read_route.arguments` names only `project_id` and `delivery_id`.
- **Cross-workspace file-scope handoff limitation (CL-665):** Offering a file-scoped claim across different workspaces via `work_handoff_accept` currently hits `file_scope_proof_invalid` because `file_scopes.rs` does not resolve offered scopes when `args["file_scopes"]` is omitted; same-workspace handoff works cleanly.
- **Debug build timings:** Durations reflect `debug` binaries on one loopback host; re-measure after release deployment.

## Reproduction

```sh
CHECKLIST_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<port>/postgres" \
  CHECKLIST_EFFORT_OUT_DIR=<scratch-dir> CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \
  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \
    --test workflow_effort generate_workflow_effort_baseline -- --ignored --nocapture

CHECKLIST_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<port>/postgres" \
  CHECKLIST_EFFORT_LEGACY_JSON=<scratch-dir>/workflow-effort-baseline.json \
  CHECKLIST_EFFORT_OUT_DIR=docs/server CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \
  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \
    --test workflow_effort_compare generate_workflow_effort_comparison -- --ignored --nocapture
```
