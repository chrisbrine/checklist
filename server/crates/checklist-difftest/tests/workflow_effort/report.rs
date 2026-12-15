use super::metrics::{BaselineReport, DiscoverySummary, RoleCostRanking, WorkflowSummary};
use std::{fmt::Write as _, fs, path::Path};

const ALWAYS_FORBIDDEN: &[&str] = &[
    "Bearer ",
    "agent.access.",
    "owner.access.",
    "machine.access.",
    "claim_token",
    "-----BEGIN ",
    "/home/",
    "/Users/",
    "/workspaces/",
    "/tmp/",
    "a3854aea-",
    "e2272b3e-",
    "3fd8b26a-",
    "2160e2eb-",
    "CL-T155",
];

pub(super) fn verify_sanitized(text: &str, extra_forbidden: &[&str]) -> Result<(), String> {
    for pattern in ALWAYS_FORBIDDEN.iter().chain(extra_forbidden.iter()) {
        if !pattern.is_empty() && text.contains(pattern) {
            return Err(format!("sanitizer blocked forbidden pattern: {pattern}"));
        }
    }
    Ok(())
}

pub(super) fn render_json(report: &BaselineReport) -> String {
    let mut out = serde_json::to_string_pretty(&report.to_json()).expect("serialize baseline JSON");
    out.push('\n');
    out
}

pub(super) fn render_markdown(report: &BaselineReport) -> String {
    let mut md = String::with_capacity(8192);
    write_header(&mut md, report);
    write_scenario_inputs(&mut md, report);
    write_discovery_section(&mut md, &report.discovery);
    write_workflow_summary(&mut md, &report.workflows);
    write_role_rankings(&mut md, &report.role_rankings);
    write_workflow_steps(&mut md, &report.workflows);
    write_repro_footer(&mut md);
    md
}

pub(super) fn write_report_files(
    out_dir: &Path,
    report: &BaselineReport,
    extra_forbidden: &[&str],
) {
    let json = render_json(report);
    let md = render_markdown(report);
    verify_sanitized(&json, extra_forbidden).expect("JSON report failed sanitization check");
    verify_sanitized(&md, extra_forbidden).expect("Markdown report failed sanitization check");
    fs::create_dir_all(out_dir).expect("create baseline output directory");
    fs::write(out_dir.join("workflow-effort-baseline.json"), json).expect("write baseline JSON");
    fs::write(out_dir.join("workflow-effort-baseline.md"), md).expect("write baseline Markdown");
}

fn write_header(md: &mut String, report: &BaselineReport) {
    let m = &report.metadata;
    let _ = writeln!(md, "# Agent Workflow Effort Baseline (CL-631)\n");
    let _ = writeln!(
        md,
        "Pre-change reproducible baseline for Pass 29 (`CL-631`) measuring real Checklist \
         server + client MCP effort on a representative disposable board.\n"
    );
    let _ = writeln!(md, "## Run Environment & Versions\n");
    let _ = writeln!(md, "| Field | Value |");
    let _ = writeln!(md, "| --- | --- |");
    let _ = writeln!(md, "| Server version | `{}` |", m.server_version);
    let _ = writeln!(md, "| Client version | `{}` |", m.client_version);
    let _ = writeln!(md, "| MCP protocol | `{}` |", m.mcp_protocol);
    let _ = writeln!(md, "| PostgreSQL | `{}` |", m.postgres_version);
    let _ = writeln!(md, "| Build profile | `{}` |", m.build_profile);
    let _ = writeln!(md, "| Git commit | `{}` |", m.git_commit);
    let _ = writeln!(md, "| Warmup runs | {} |", m.warmup_runs);
    let _ = writeln!(md, "| Measured runs | {} |", m.measured_runs);
    let _ = writeln!(
        md,
        "| Model time | `0.00 ms` (deterministic synthetic driver; service vs driver overhead separated) |\n"
    );
}

fn write_scenario_inputs(md: &mut String, report: &BaselineReport) {
    let s = &report.scenario_inputs;
    let _ = writeln!(md, "## Scenario Inputs (Synthetic Disposable Board)\n");
    let _ = writeln!(md, "| Dimension | Value |");
    let _ = writeln!(md, "| --- | --- |");
    let _ = writeln!(
        md,
        "| Projects | {} (`SYN` primary + `SIB` sibling) |",
        s["projects"]
    );
    let _ = writeln!(
        md,
        "| Project brief & pins | {} B brief, {} pinned decisions, `agent_rule_changes={}` |",
        s["project_brief_bytes"],
        s["pinned_decisions"],
        s["agent_rule_changes"].as_str().unwrap_or("allowed"),
    );
    let _ = writeln!(
        md,
        "| Taxonomy | {} statuses, {} tags, {} epics |",
        s["statuses"], s["tags"], s["epics"]
    );
    let _ = writeln!(
        md,
        "| Tickets (30 total) | {} Ready, {} Draft, {} Active, {} Review, {} Blocked, {} Done |",
        s["tickets_by_state"]["queued_ready"],
        s["tickets_by_state"]["queued_draft"],
        s["tickets_by_state"]["active"],
        s["tickets_by_state"]["review"],
        s["tickets_by_state"]["blocked"],
        s["tickets_by_state"]["done"],
    );
    let _ = writeln!(
        md,
        "| Ticket content | {} B brief, {} acceptance items/ticket, {} seeded notes across {} tickets |",
        s["ticket_brief_bytes"],
        s["acceptance_items_per_ticket"],
        s["seeded_notes_total"],
        s["tickets_with_notes"],
    );
    let _ = writeln!(
        md,
        "| Prerequisite links | {} satisfied Done prereq, {} open blocking prereq |",
        s["prerequisite_links"]["satisfied_done"], s["prerequisite_links"]["open_blocking"]
    );
    let _ = writeln!(
        md,
        "| Preexisting Triages | 1 unstarted plan ({} members), 1 active Triage ({} members) |",
        s["preexisting_triages"]["unstarted_plan_members"],
        s["preexisting_triages"]["active_orchestrated_members"],
    );
    let _ = writeln!(
        md,
        "| Synthetic evidence sizes | {} B staged report attachment, {} B review evidence report |\n",
        s["synthetic_attachment_bytes"], s["synthetic_review_report_bytes"]
    );
}

fn write_discovery_section(md: &mut String, discovery: &[DiscoverySummary]) {
    let _ = writeln!(md, "## Tool Discovery (Separate from Workflow Calls)\n");
    let _ = writeln!(
        md,
        "Measured via `tools/list` per role before workflow execution; zero `tools/list` \
         calls are mixed into individual workflow step counts. `HTTP Wire Bytes` is the \
         raw server `/mcp` response; `Client Tools Bytes` is the post-augmentation `tools` \
         array returned by `checklist-client` (which expands write/asset schemas locally).\n"
    );
    let _ = writeln!(
        md,
        "| Role | Tools | Sets W/C/R/A/none | Deprecated-Field Tools (Fields) | HTTP Wire Bytes | Client Tools Bytes | Description Bytes | Schema Bytes | Service p50 / p95 (ms) | Client p50 / p95 (ms) | Driver p50 (ms) | Model (ms) |"
    );
    let _ = writeln!(
        md,
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for d in discovery {
        let c = &d.counts;
        let t = &d.timing;
        let _ = writeln!(
            md,
            "| `{}` | {} | {} | {} ({}) | {} | {} | {} | {} | {:.2} / {:.2} | {:.2} / {:.2} | {:.2} | {:.2} |",
            c.role,
            c.tool_count,
            c.set_counts.map(|count| count.to_string()).join("/"),
            c.deprecated_field_tools,
            c.deprecated_fields,
            c.response_wire_bytes,
            c.tools_array_bytes,
            c.description_prose_bytes,
            c.input_schema_bytes,
            t.service_p50_ms,
            t.service_p95_ms,
            t.client_p50_ms,
            t.client_p95_ms,
            t.driver_p50_ms,
            t.model_ms,
        );
    }
    md.push('\n');
}

fn write_workflow_summary(md: &mut String, workflows: &[WorkflowSummary]) {
    let _ = writeln!(md, "## Workflow Totals (Individual Responses Only)\n");
    let _ = writeln!(
        md,
        "| Workflow | Group | Role | MCP Calls | HTTP Reqs | Retries | Req Bytes | Wire Resp Bytes | Structured Bytes | Wire/Struct | Service p50 / p95 (ms) | Client p50 / p95 (ms) | Driver p50 (ms) | Model (ms) |"
    );
    let _ = writeln!(
        md,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for wf in workflows {
        let u = &wf.tally;
        let ratio = if u.structured_content_bytes > 0 {
            u.response_wire_bytes as f64 / u.structured_content_bytes as f64
        } else {
            0.0
        };
        let t = &wf.timing;
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | {} | {} | {} | {} | {} | {} | {:.2}x | {:.2} / {:.2} | {:.2} / {:.2} | {:.2} | {:.2} |",
            wf.id,
            wf.group,
            wf.primary_role,
            u.mcp_calls,
            u.http_requests,
            u.retries,
            u.request_bytes,
            u.response_wire_bytes,
            u.structured_content_bytes,
            ratio,
            t.service_p50_ms,
            t.service_p95_ms,
            t.client_p50_ms,
            t.client_p95_ms,
            t.driver_p50_ms,
            t.model_ms,
        );
    }
    md.push('\n');
}

fn write_role_rankings(md: &mut String, rankings: &[RoleCostRanking]) {
    let _ = writeln!(md, "## Largest Cost Steps by Role\n");
    for role in rankings {
        let _ = writeln!(
            md,
            "### Role: `{}` (Discovery: {} tools, {} B; Workflow totals: {} MCP calls, {} HTTP reqs, {} retries, {} B wire / {} B structured)\n",
            role.role,
            role.discovery_tools,
            role.discovery_wire_bytes,
            role.total_mcp_calls,
            role.total_http_requests,
            role.total_retries,
            role.total_response_wire_bytes,
            role.total_structured_content_bytes,
        );
        write_role_table(
            md,
            "Top steps by serialized wire bytes",
            &role.by_wire_bytes,
        );
        write_role_table(
            md,
            "Top steps by median service latency",
            &role.by_service_p50_ms,
        );
        write_role_table(
            md,
            "Top steps by HTTP request count",
            &role.by_http_requests,
        );
    }
}

fn write_role_table(md: &mut String, heading: &str, items: &[super::metrics::RoleStepCost]) {
    let _ = writeln!(md, "**{heading}:**\n");
    let _ = writeln!(
        md,
        "| Rank | Workflow | Step | Tool | MCP | HTTP | Retries | Wire Bytes | Structured Bytes | Service p50 (ms) | Client p50 (ms) |"
    );
    let _ = writeln!(
        md,
        "| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for (idx, item) in items.iter().enumerate() {
        let _ = writeln!(
            md,
            "| {} | `{}` | `{}` | `{}` | {} | {} | {} | {} | {} | {:.2} | {:.2} |",
            idx + 1,
            item.workflow,
            item.step,
            item.tool,
            item.mcp_calls,
            item.http_requests,
            item.retries,
            item.response_wire_bytes,
            item.structured_content_bytes,
            item.service_p50_ms,
            item.client_p50_ms,
        );
    }
    md.push('\n');
}

fn write_workflow_steps(md: &mut String, workflows: &[WorkflowSummary]) {
    let _ = writeln!(md, "## Per-Step Breakdown\n");
    for wf in workflows {
        let _ = writeln!(md, "### `{}` (`{}`)\n", wf.id, wf.group);
        let _ = writeln!(
            md,
            "| Step | Role | Tool | MCP | HTTP (mcp/admit/up/put) | Waits | Retries | Req B | Wire B | Struct B | Service p50/p95 (ms) | Client p50/p95 (ms) |"
        );
        let _ = writeln!(
            md,
            "| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
        );
        for s in &wf.steps {
            let sc = &s.counts;
            let u = &sc.tally;
            let c = &u.http_classes;
            let _ = writeln!(
                md,
                "| `{}` | `{}` | `{}` | {} | {}/{}/{}/{} | {} | {} | {} | {} | {} | {:.2} / {:.2} | {:.2} / {:.2} |",
                sc.step,
                sc.role,
                sc.tool,
                u.mcp_calls,
                c.mcp,
                c.command_admission,
                c.object_upload,
                c.transfer_put,
                u.operation_waits,
                u.retries,
                u.request_bytes,
                u.response_wire_bytes,
                u.structured_content_bytes,
                s.timing.service_p50_ms,
                s.timing.service_p95_ms,
                s.timing.client_p50_ms,
                s.timing.client_p95_ms,
            );
        }
        md.push('\n');
    }
}

fn write_repro_footer(md: &mut String) {
    let _ = writeln!(md, "## Reproduction\n");
    let _ = writeln!(
        md,
        "Run against any disposable loopback PostgreSQL 19 instance (no Garage or Docker required):\n"
    );
    let _ = writeln!(md, "```sh");
    let _ = writeln!(
        md,
        "CHECKLIST_TEST_DATABASE_URL=\"postgres://postgres@127.0.0.1:<port>/postgres\" \\"
    );
    let _ = writeln!(md, "  CHECKLIST_EFFORT_OUT_DIR=docs/server \\");
    let _ = writeln!(md, "  CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \\");
    let _ = writeln!(
        md,
        "  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \\"
    );
    let _ = writeln!(
        md,
        "    --test workflow_effort generate_workflow_effort_baseline -- --ignored --nocapture"
    );
    let _ = writeln!(md, "```");
}
