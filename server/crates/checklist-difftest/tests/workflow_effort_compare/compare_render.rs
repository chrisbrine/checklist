use super::{
    budgets::{DISCOVERY_BUDGETS, WORKFLOW_BUDGETS},
    compare_model::{
        ComparisonReport, PairDelta, RegressionFinding, ms, num, pair_delta_json, pct_delta,
    },
    sanitize,
};
use serde_json::{Value, json};
use std::{fmt::Write as _, fs, path::Path};

const DISC_KEYS: &[&str] = &[
    "tool_count",
    "deprecated_fields",
    "response_wire_bytes",
    "tools_array_bytes",
];
const WF_KEYS: &[&str] = &[
    "mcp_calls",
    "http_requests",
    "response_wire_bytes",
    "structured_content_bytes",
];

pub(super) fn render_comparison_json(r: &ComparisonReport) -> String {
    let regs: Vec<Value> = r.regressions.iter().map(|x| {
        json!({"scope": x.scope, "subject": x.subject, "metric": x.metric, "before": x.before, "after": x.after, "delta_pct": x.delta_pct, "explanation": x.explanation})
    }).collect();
    let map = |rows: &[PairDelta], keys: &[&str]| -> Vec<Value> {
        rows.iter().map(|d| pair_delta_json(d, keys)).collect()
    };
    let (b, p) = (&r.baseline_meta, &r.post_meta);
    let doc = json!({
        "metadata": {
            "schema_version": 1, "ticket": "CL-666", "baseline_ticket": "CL-631",
            "baseline_git_commit": b["git_commit"], "post_overhaul_git_commit": p["git_commit"],
            "server_version": p["server_version"], "client_version": p["client_version"],
            "mcp_protocol": p["mcp_protocol"], "postgres_version": p["postgres_version"],
            "build_profile": p["build_profile"], "warmup_runs": p["warmup_runs"],
            "measured_runs": p["measured_runs"], "model_ms": 0.0,
            "timing_model": "deterministic_synthetic_driver_zero_model_time",
        },
        "scenario_inputs": r.scenario_inputs,
        "discovery_comparison": map(&r.discovery, DISC_KEYS),
        "legacy_compatible_comparison": map(&r.legacy_compatible, WF_KEYS),
        "post_overhaul_comparison": map(&r.post_overhaul, WF_KEYS),
        "correctness": r.correctness.to_json(), "regressions": regs,
        "agreed_budgets": r.budgets, "post_overhaul_raw": r.raw_v2_json,
    });
    format!("{}\n", serde_json::to_string_pretty(&doc).expect("json"))
}

pub(super) fn render_comparison_markdown(r: &ComparisonReport) -> String {
    let mut md = String::with_capacity(12_288);
    write_env(&mut md, r);
    write_discovery(&mut md, &r.discovery);
    write_workflows(
        &mut md,
        "Legacy-Compatible Workflows (Exact CL-631 Call Sequences)",
        "Identical 9 baseline tool sequences on the same 30-ticket board.",
        &r.legacy_compatible,
    );
    write_workflows(
        &mut md,
        "Post-Overhaul Streamlined Workflows (`v2`) vs CL-631 Baseline",
        "Same user goals with Pass 30-35 tools.",
        &r.post_overhaul,
    );
    write_correctness_and_notes(&mut md, r);
    write_regressions(&mut md, &r.regressions);
    write_budgets(&mut md, r);
    write_limitations_and_repro(&mut md);
    md
}

pub(super) fn write_comparison_files(out_dir: &Path, r: &ComparisonReport, forbidden: &[&str]) {
    let (json_text, md_text) = (render_comparison_json(r), render_comparison_markdown(r));
    sanitize::verify_sanitized(&json_text, forbidden).expect("comparison JSON sanitized");
    sanitize::verify_sanitized(&md_text, forbidden).expect("comparison Markdown sanitized");
    fs::create_dir_all(out_dir).expect("create comparison output dir");
    fs::write(out_dir.join("workflow-effort-comparison.json"), json_text).expect("write JSON");
    fs::write(out_dir.join("workflow-effort-comparison.md"), md_text).expect("write Markdown");
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn dcell(b: u64, a: u64) -> String {
    format!("{b} -> {a} ({:+.1}%)", pct_delta(b as f64, a as f64))
}
fn mscell(b: &Value, a: &Value, k50: &str, k95: &str) -> String {
    format!(
        "{:.2}/{:.2} -> {:.2}/{:.2}",
        ms(b, k50),
        ms(b, k95),
        ms(a, k50),
        ms(a, k95)
    )
}

fn write_env(md: &mut String, r: &ComparisonReport) {
    let (b, p, inp) = (&r.baseline_meta, &r.post_meta, &r.scenario_inputs);
    let (bg, pg) = (s(b, "git_commit"), s(p, "git_commit"));
    let (bs, bc) = (s(b, "server_version"), s(b, "client_version"));
    let (ps, pc) = (s(p, "server_version"), s(p, "client_version"));
    let (bm, pm) = (s(b, "mcp_protocol"), s(p, "mcp_protocol"));
    let (bpg, ppg) = (s(b, "postgres_version"), s(p, "postgres_version"));
    let (bpr, ppr) = (s(b, "build_profile"), s(p, "build_profile"));
    let (bw, br, pw, pr) = (
        &b["warmup_runs"],
        &b["measured_runs"],
        &p["warmup_runs"],
        &p["measured_runs"],
    );
    let (n_p, n_t, n_n) = (
        &inp["projects"],
        &inp["tickets_total"],
        &inp["seeded_notes_total"],
    );
    let _ = write!(
        md,
        "# Agent Workflow Effort Comparison (CL-666 vs CL-631 Baseline)\n\n\
         Before-and-after reproducible comparison on the identical 30-ticket disposable board.\n\n\
         ## Run Environment, Pinned Inputs & Host Versions\n\n\
         | Field | Baseline (`CL-631`) | Post-Overhaul (`CL-666`) |\n| --- | --- | --- |\n\
         | Git commit | `{bg}` | `{pg}` |\n| Server / Client | `{bs}` / `{bc}` | `{ps}` / `{pc}` |\n\
         | MCP protocol | `{bm}` | `{pm}` |\n| PostgreSQL | `{bpg}` | `{ppg}` |\n\
         | Build profile | `{bpr}` | `{ppr}` |\n| Sample counts | {bw} warmup + {br} measured | {pw} warmup + {pr} measured |\n\
         | Model time | `0.00 ms` (deterministic driver) | `0.00 ms` (deterministic driver) |\n\
         | Disposable board | {n_p} projects (`SYN`+`SIB`), {n_t} tickets, {n_n} notes | Identical `TemplateBoard` fixture |\n\n",
    );
}

fn write_discovery(md: &mut String, rows: &[PairDelta]) {
    md.push_str("## Tool Discovery by Role (`tools/list`, Separate from Workflows)\n\n| Role | Tools | Deprecated | HTTP Wire Bytes (Delta) | Client Tools Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |\n| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for d in rows {
        let (b, a, role) = (&d.before, &d.after, &d.role);
        let tools = format!("{} -> {}", num(b, "tool_count"), num(a, "tool_count"));
        let dep = format!(
            "{} -> {}",
            num(b, "deprecated_fields"),
            num(a, "deprecated_fields")
        );
        let wire = dcell(num(b, "response_wire_bytes"), num(a, "response_wire_bytes"));
        let cli_b = dcell(num(b, "tools_array_bytes"), num(a, "tools_array_bytes"));
        let svc = mscell(b, a, "service_p50_ms", "service_p95_ms");
        let cli = mscell(b, a, "client_p50_ms", "client_p95_ms");
        let _ = writeln!(
            md,
            "| `{role}` | {tools} | {dep} | {wire} | {cli_b} | {svc} | {cli} |"
        );
    }
    md.push('\n');
}

fn write_workflows(md: &mut String, title: &str, intro: &str, rows: &[PairDelta]) {
    let _ = write!(
        md,
        "## {title}\n\n{intro}\n\n| Workflow | Role | MCP Calls (Delta) | Retries | Wire Resp Bytes (Delta) | Struct Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |\n| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n"
    );
    for w in rows {
        let (b, a, role) = (&w.before, &w.after, &w.role);
        let calls = dcell(num(b, "mcp_calls"), num(a, "mcp_calls"));
        let ret = format!("{} -> {}", num(b, "retries"), num(a, "retries"));
        let wire = dcell(num(b, "response_wire_bytes"), num(a, "response_wire_bytes"));
        let st = dcell(
            num(b, "structured_content_bytes"),
            num(a, "structured_content_bytes"),
        );
        let svc = mscell(b, a, "service_p50_ms", "service_p95_ms");
        let cli = mscell(b, a, "client_p50_ms", "client_p95_ms");
        let lbl = if w.baseline_id == w.current_id {
            format!("`{}`", w.current_id)
        } else {
            format!("`{}` vs `{}`", w.current_id, w.baseline_id)
        };
        let _ = writeln!(
            md,
            "| {lbl} | `{role}` | {calls} | {ret} | {wire} | {st} | {svc} | {cli} |"
        );
    }
    md.push('\n');
}

fn write_correctness_and_notes(md: &mut String, r: &ComparisonReport) {
    let c = &r.correctness;
    let (ld, de, sc, pm, rd, ok) = (
        c.lost_directions,
        c.duplicate_effects,
        c.stale_conflict_prevented,
        c.preflight_mutated_state,
        c.review_completed_to_done,
        c.all_steps_succeeded,
    );
    let _ = write!(
        md,
        "## Correctness & Usefulness Alongside Speed (AC 2)\n\n\
         | Check | Observed | Requirement |\n| --- | --- | --- |\n\
         | Lost owner directions (`resume_worker_v2`) | `{ld}` | `0` (`work_resume` -> `work_checkpoint` -> `message_ack(addressed)`) |\n\
         | Duplicate effects (`message_and_reply_v2`, `triage_planning_v2`) | `{de}` | `0` (exact replay yields 1 delivery; bulk assign yields exact 3 members) |\n\
         | Stale conflict prevented (`pickup_conflict_retry_v2`) | `{sc}` | `true` (`REVISION_CONFLICT` refused before `work_resume` recovery) |\n\
         | Preflight mutated state (`work_validate`) | `{pm}` | `false` (`work_validate` read-only on submit and review) |\n\
         | Independent review reached Done (`review_v2`) | `{rd}` | `true` (`verdict=pass`, `completion.completed=true`) |\n\
         | All workflow steps succeeded | `{ok}` | `true` |\n\n\
         ## Measurements That Cannot Be Directly Compared\n\n\
         - **Streamlined (`v2`) vs baseline tool paths:** `v2` workflows achieve the same goals with Pass 30-35 tools; per-tool regressions are isolated in the Legacy-Compatible table.\n\
         - **`ticket_creation_v2` vs `ticket_creation`:** `ticket_creation_v2` measures 1-call Ready creation assuming the Epic ID is already known from startup context, whereas `ticket_creation` also ran `epic_list` + `taxonomy_get`.\n\
         - **`resume_worker_v2` vs `resume_worker`:** `resume_worker_v2` additionally injects a signed owner direction and closes it via `message_ack(stage=addressed, response_ref)`.\n\
         - **`submission_v2` vs `submission`:** `submission_v2` intentionally adds read-only `work_validate` before `work_submit` (+1 MCP call) to prevent invalid mutations.\n\
         - **Zero model time (`model_ms = 0.00`) & debug profile:** Measures HTTPS MCP + PostgreSQL 19 + ObjectStack overhead without LLM inference or release-build SLAs.\n\n",
    );
}

fn write_regressions(md: &mut String, regs: &[RegressionFinding]) {
    md.push_str("## Regression Investigation\n\n");
    if regs.is_empty() {
        md.push_str("No call-count, retry, serialized-byte, or >10% median service-latency regressions were detected.\n\n");
        return;
    }
    md.push_str("| Scope | Subject | Metric | Before | After | Delta | Investigation |\n| --- | --- | --- | ---: | ---: | ---: | --- |\n");
    for r in regs {
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | {:.2} | {:.2} | {:+.1}% | {} |",
            r.scope, r.subject, r.metric, r.before, r.after, r.delta_pct, r.explanation
        );
    }
    md.push('\n');
}

fn write_budgets(md: &mut String, r: &ComparisonReport) {
    let disc = r.raw_v2_json["discovery"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let wfs = r.raw_v2_json["workflows"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    md.push_str("## Agreed Budget Guards (`workflow_effort_compare`)\n\nEnforced by non-ignored `workflow_effort_budget_guards_single_run` (skips when `CHECKLIST_TEST_DATABASE_URL` is unset).\n\n| Role | Max Tools | Max Deprecated | Max Wire Bytes | Max Client Tools Bytes | Measured Wire Bytes |\n| --- | ---: | ---: | ---: | ---: | ---: |\n");
    for &(role, mt, mw, mc) in DISCOVERY_BUDGETS {
        let measured = disc
            .iter()
            .find(|d| d["role"] == role)
            .map_or(0, |d| num(d, "response_wire_bytes"));
        let _ = writeln!(md, "| `{role}` | {mt} | 0 | {mw} | {mc} | {measured} |");
    }
    md.push_str("\n| Workflow (`v2`) | Max MCP Calls | Max Retries | Max Wire Bytes | Max Service p50 (ms) | Measured Wire / p50 ms |\n| --- | ---: | ---: | ---: | ---: | ---: |\n");
    for &(id, mc, mr, mw, mp) in WORKFLOW_BUDGETS {
        let m = wfs.iter().find(|w| w["id"] == id);
        let (wb, p50) = (
            m.map_or(0, |w| num(w, "response_wire_bytes")),
            m.map_or(0.0, |w| ms(w, "service_p50_ms")),
        );
        let _ = writeln!(
            md,
            "| `{id}` | {mc} | {mr} | {mw} | {mp:.0} | {wb} / {p50:.2} |"
        );
    }
    md.push('\n');
}

fn write_limitations_and_repro(md: &mut String) {
    md.push_str(concat!(
        "## Unresolved Limitations\n\n",
        "- **No live LLM or provider inference observed:** `model_ms` is `0.00 ms`; token savings are inferred from serialized MCP payload bytes, not observed provider billing or reasoning turns.\n",
        "- **No live T3 container wake or macOS Secure Enclave app turn in this benchmark:** Host delivery and native Mac routes are qualified separately (`pass36_host_delivery`, `CL-664`).\n",
        "- **Per-reply `_checklist.pending_notes` amplification (CL-650 follow-up):** When a worker holds unread notes, `_checklist.pending_notes` (up to 8 items) repeats a ~212 B AEAD `notification_ref` in both `item.notification_ref` and `item.read_route.arguments.notification_ref` across both `content[0].text` and `structuredContent` (~12-20 KB wire/call). Compacting `read_route` would cut another ~60-80 KB from multi-step worker workflows.\n",
        "- **Cross-workspace file-scope handoff limitation (CL-665):** Offering a file-scoped claim across different workspaces via `work_handoff_accept` currently hits `file_scope_proof_invalid` because `file_scopes.rs` does not resolve offered scopes when `args[\"file_scopes\"]` is omitted; same-workspace handoff works cleanly.\n",
        "- **Debug build timings:** Durations reflect `debug` binaries on one loopback host; re-measure after release deployment.\n\n",
        "## Reproduction\n\n```sh\n",
        "CHECKLIST_TEST_DATABASE_URL=\"postgres://postgres@127.0.0.1:<port>/postgres\" \\\n",
        "  CHECKLIST_EFFORT_OUT_DIR=<scratch-dir> CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \\\n",
        "  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \\\n",
        "    --test workflow_effort generate_workflow_effort_baseline -- --ignored --nocapture\n\n",
        "CHECKLIST_TEST_DATABASE_URL=\"postgres://postgres@127.0.0.1:<port>/postgres\" \\\n",
        "  CHECKLIST_EFFORT_LEGACY_JSON=<scratch-dir>/workflow-effort-baseline.json \\\n",
        "  CHECKLIST_EFFORT_OUT_DIR=docs/server CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \\\n",
        "  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \\\n",
        "    --test workflow_effort_compare generate_workflow_effort_comparison -- --ignored --nocapture\n```\n",
    ));
}
