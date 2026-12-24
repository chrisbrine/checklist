//! Offline deterministic cold vs warm startup byte, call, and host tool-result offload
//! benchmark using the real `context_versions`, MCP `encode_mcp_output`, and stdio framing codecs.

use checklist_api::base::mcp::wire_format::{McpResultFormat, encode_mcp_output};
use checklist_api_registry::registry::BOUNDED_RAW_BYTES;
use checklist_client_transport::frames::write_frame;
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use serde_json::{Value, json};

const OFFLOAD_THRESHOLDS: [(&str, usize); 3] = [
    ("claude_10k", 10 * 1024),
    ("codex_16k", 16 * 1024),
    ("host_32k", 32 * 1024),
];
const KEY: [u8; 32] = [0x71; 32];
const NOW: i64 = 1_766_500_000;

struct CallMeasure {
    payload_bytes: usize,
    stdio_bytes: usize,
    internal_compact_bytes: usize,
}

struct SequenceStats {
    label: &'static str,
    calls: usize,
    payload_bytes: usize,
    stdio_bytes: usize,
    internal_compact_bytes: usize,
    offloads_10k: usize,
    offloads_16k: usize,
    offloads_32k: usize,
    per_call: Vec<(&'static str, usize, usize, usize)>,
}

struct BenchReplies {
    scope_resolve: Value,
    full_resolve: Value,
    cold_ctx: Value,
    warm_ctx: Value,
    cold_resume: Value,
    warm_resume: Value,
    triages_all: Value,
    triages_active: Value,
    my_work_broad: Value,
    my_work_assigned: Value,
}

fn build_bench_replies() -> BenchReplies {
    let binding = json!(["inc-1", "sess-1", "sess-1", 1, 1, 1]);
    let scope = VersionScope {
        binding: &binding,
        key: &KEY,
        now: NOW,
    };
    let ticket = TicketScope {
        project: "proj-cl",
        kind: "work",
        tags: &[],
    };
    let full_project = realistic_full_project();
    let scope_resolve = realistic_scope_resolve();
    let full_resolve = realistic_full_resolve(&full_project);
    let (cold_ctx, warm_ctx, versions) = build_task_contexts(&scope, &ticket, &full_project);
    let (cold_resume, warm_resume) = build_work_resumes(&scope, &ticket, &full_project, &versions);
    let triages_all = realistic_triage_list(4, 159);
    let triages_active = realistic_triage_list(4, 0);
    let my_work_broad = realistic_my_work(20);
    let my_work_assigned = realistic_my_work(0);

    assert!(full_resolve.to_string().len() > 14_000);
    assert!(scope_resolve.to_string().len() < 1_000);
    assert_eq!(triages_all["groups"].as_array().unwrap().len(), 163);
    assert_eq!(triages_active["groups"].as_array().unwrap().len(), 4);
    assert_eq!(
        warm_ctx["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"])
    );
    assert_eq!(
        warm_resume["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"])
    );
    assert!(warm_resume.get("relevant_decisions").is_none());
    BenchReplies {
        scope_resolve,
        full_resolve,
        cold_ctx,
        warm_ctx,
        cold_resume,
        warm_resume,
        triages_all,
        triages_active,
        my_work_broad,
        my_work_assigned,
    }
}

pub(super) async fn run() {
    let r = build_bench_replies();
    let legacy = summarize(
        "legacy_broad_cold",
        &[
            ("project_resolve(full)", &r.full_resolve),
            ("my_work(suggestions=true)", &r.my_work_broad),
            ("triage_list(archived=true)", &r.triages_all),
            ("task_context(cold)", &r.cold_ctx),
            ("work_resume(cold)", &r.cold_resume),
        ],
    )
    .await;
    let cold = summarize(
        "cl719_lightweight_cold",
        &[
            ("project_resolve(scope)", &r.scope_resolve),
            ("my_work(default)", &r.my_work_assigned),
            ("triage_list(default)", &r.triages_active),
            ("task_context(cold)", &r.cold_ctx),
        ],
    )
    .await;
    let warm = summarize(
        "cl719_lightweight_warm",
        &[
            ("project_resolve(scope)", &r.scope_resolve),
            ("my_work(default)", &r.my_work_assigned),
            ("triage_list(default)", &r.triages_active),
            ("task_context(warm)", &r.warm_ctx),
            ("work_resume(warm)", &r.warm_resume),
        ],
    )
    .await;
    assert!(cold.payload_bytes * 2 < legacy.payload_bytes);
    assert!(warm.payload_bytes * 5 < legacy.payload_bytes);
    assert_eq!(warm.offloads_10k + warm.offloads_16k + warm.offloads_32k, 0);
    assert!(legacy.offloads_10k >= 4);
    print_report(&[legacy, cold, warm]);
}

async fn measure_payload(payload: &Value) -> CallMeasure {
    let payload_bytes = serde_json::to_vec(payload).unwrap().len();
    let legacy_wire = encode_reply(payload, McpResultFormat::LegacyDual);
    let compact_wire = encode_reply(payload, McpResultFormat::StructuredV1);
    let parsed: Value = serde_json::from_str(&legacy_wire).unwrap();
    let mut stdio = Vec::new();
    write_frame(&mut stdio, &parsed).await.unwrap();
    CallMeasure {
        payload_bytes,
        stdio_bytes: stdio.len(),
        internal_compact_bytes: compact_wire.len(),
    }
}

fn encode_reply(payload: &Value, fmt: McpResultFormat) -> String {
    let mut result = checklist_api::base::mcp::wire_format::maybe_compact_tool_result(
        false,
        payload.clone(),
        fmt,
    );
    encode_mcp_output(
        &json!(1),
        (false, fmt),
        true,
        &mut result,
        None,
        BOUNDED_RAW_BYTES,
    )
    .unwrap()
}

async fn summarize(label: &'static str, replies: &[(&'static str, &Value)]) -> SequenceStats {
    let mut stats = SequenceStats {
        label,
        calls: replies.len(),
        payload_bytes: 0,
        stdio_bytes: 0,
        internal_compact_bytes: 0,
        offloads_10k: 0,
        offloads_16k: 0,
        offloads_32k: 0,
        per_call: Vec::with_capacity(replies.len()),
    };
    for (name, reply) in replies {
        let m = measure_payload(reply).await;
        stats.payload_bytes += m.payload_bytes;
        stats.stdio_bytes += m.stdio_bytes;
        stats.internal_compact_bytes += m.internal_compact_bytes;
        stats.per_call.push((
            name,
            m.payload_bytes,
            m.stdio_bytes,
            m.internal_compact_bytes,
        ));
        if m.payload_bytes > OFFLOAD_THRESHOLDS[0].1 {
            stats.offloads_10k += 1;
        }
        if m.payload_bytes > OFFLOAD_THRESHOLDS[1].1 {
            stats.offloads_16k += 1;
        }
        if m.payload_bytes > OFFLOAD_THRESHOLDS[2].1 {
            stats.offloads_32k += 1;
        }
    }
    stats
}

fn print_report(rows: &[SequenceStats]) {
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let calls_detail: Vec<Value> = r
                .per_call
                .iter()
                .map(|(n, p, s, c)| {
                    json!({"call": n, "payload_bytes": p, "host_stdio_bytes": s, "internal_structured_v1_bytes": c})
                })
                .collect();
            json!({
                "scenario": r.label,
                "calls": r.calls,
                "payload_bytes": r.payload_bytes,
                "host_stdio_bytes": r.stdio_bytes,
                "internal_structured_v1_bytes": r.internal_compact_bytes,
                "offloads_over_10k": r.offloads_10k,
                "offloads_over_16k": r.offloads_16k,
                "offloads_over_32k": r.offloads_32k,
                "per_call": calls_detail,
            })
        })
        .collect();
    println!("CL719_OFFLINE_METRICS {}", json!({"scenarios": items}));
}

fn realistic_full_project() -> Value {
    let pins: Vec<Value> = (1..=4)
        .map(|n| {
            json!({
                "id": format!("pin-{n}"),
                "title": format!("Owner pinned decision {n}"),
                "revision": n,
                "origin": "agent",
                "task_kinds": [],
                "tag_ids": [],
                "body": "Owner direction and workflow boundary for Checklist startup and reviews. ".repeat(36),
            })
        })
        .collect();
    json!({
        "id": "proj-cl",
        "name": "Checklist",
        "key_prefix": "CL",
        "revision": 32,
        "brief": "Project brief detailing architecture, quality gates, and review boundaries. ".repeat(35),
        "brief_revision": 2,
        "decisions_revision": 14,
        "pinned_decisions": pins,
        "policy": {
            "agent_rule_changes": "allowed",
            "allow_human_decision_evidence": false,
            "allowed_providers": ["codex", "claude", "gemini"],
            "required_gates": ["review"],
            "review_batch_policy": "complete_passing_independently",
            "routing_preset": "shared",
            "task_kind_overrides": [],
            "roles": {
                "coordinator": {"providers": ["codex", "claude", "gemini"], "preferred_provider": "codex", "preferred_models": []},
                "implementer": {"providers": ["codex", "claude", "gemini"], "preferred_provider": "codex", "preferred_models": []},
                "reviewer": {"providers": ["codex", "claude", "gemini"], "preferred_provider": "codex", "preferred_models": []}
            }
        },
        "previous_context_revision_id": "ctx-prev-1"
    })
}

fn realistic_scope_resolve() -> Value {
    let candidates: Vec<Value> = ["CL", "HEIR", "ME", "SH", "VF"]
        .iter()
        .enumerate()
        .map(|(i, prefix)| {
            json!({
                "id": format!("proj-{}", prefix.to_lowercase()),
                "name": format!("Project {prefix}"),
                "key_prefix": prefix,
                "archived": false,
                "revision": 10 + i,
                "access": if i == 0 { "binding" } else { "workspace" }
            })
        })
        .collect();
    json!({
        "state": "registered",
        "detail_level": "scope",
        "project_id": "proj-cl",
        "selected_by": "binding",
        "binding_source": "folder",
        "home_project_id": "proj-cl",
        "candidates": candidates,
        "candidate_count": 5,
        "candidates_truncated": false,
        "duplicate_key_prefixes": []
    })
}

fn realistic_full_resolve(project: &Value) -> Value {
    let mut full = realistic_scope_resolve();
    full["detail_level"] = json!("full");
    full["projects"] = json!([project]);
    full
}

fn build_task_contexts(
    scope: &VersionScope<'_>,
    ticket: &TicketScope<'_>,
    full_project: &Value,
) -> (Value, Value, Value) {
    let mut cold_proj = full_project.clone();
    context_versions::apply(scope, ticket, &mut cold_proj, None).unwrap();
    let versions = cold_proj["context_versions"].clone();
    let mut warm_proj = full_project.clone();
    context_versions::apply(scope, ticket, &mut warm_proj, Some(&versions)).unwrap();
    let wrap = |proj: Value| {
        json!({
            "project_id": "proj-cl",
            "task": {"id": "t-719", "key": "CL-719", "title": "Lightweight startup", "revision": 2, "kind": "work", "tag_ids": []},
            "project": proj,
            "unresolved_directions": [],
            "direction_cursor": "cur-1",
            "next_action": "claim_work"
        })
    };
    (wrap(cold_proj), wrap(warm_proj), versions)
}

fn build_work_resumes(
    scope: &VersionScope<'_>,
    ticket: &TicketScope<'_>,
    full_project: &Value,
    versions: &Value,
) -> (Value, Value) {
    let mut cold_proj = full_project.clone();
    context_versions::apply(scope, ticket, &mut cold_proj, None).unwrap();
    let cold_pins = cold_proj
        .as_object_mut()
        .unwrap()
        .remove("pinned_decisions")
        .unwrap();
    let mut warm_proj = full_project.clone();
    context_versions::apply(scope, ticket, &mut warm_proj, Some(versions)).unwrap();
    let warm_pins = warm_proj
        .as_object_mut()
        .unwrap()
        .remove("pinned_decisions");
    let build = |proj: Value, pins: Option<Value>| {
        let mut val = json!({
            "mode": "ticket",
            "read_only": true,
            "project_id": "proj-cl",
            "resume_state": "valid_continuation",
            "target": {"kind": "ticket", "id": "t-719", "key": "CL-719", "task_kind": "work", "tag_ids": [], "revision": 2},
            "project": proj,
            "new_directions": [],
            "missed_notes": [],
            "changed_inputs": {"has_changes": false}
        });
        if let Some(p) = pins {
            val["relevant_decisions"] = p;
        }
        val
    };
    (
        build(cold_proj, Some(cold_pins)),
        build(warm_proj, warm_pins),
    )
}

fn realistic_triage_list(active: usize, archived: usize) -> Value {
    let groups: Vec<Value> = (1..=(active + archived))
        .map(|i| {
            let is_arch = i > active;
            json!({
                "id": format!("triage-{i:03}"), "key": format!("CL-T{i}"), "revision": 4,
                "name": format!("Pass {i} · Coordination group"), "archived": is_arch, "plan": true,
                "orchestrator": null, "status_name": if is_arch { "Done" } else { "Active" },
                "status_category": if is_arch { "done" } else { "active" },
                "member_count": if is_arch { 0 } else { 4 }, "member_counts_by_status": {},
                "active_attention": !is_arch
            })
        })
        .collect();
    json!({"groups": groups, "detail_level": "compact"})
}

fn realistic_my_work(suggestions: usize) -> Value {
    let items: Vec<Value> = (1..=suggestions)
        .map(|i| {
            let id = format!("sugg-{i:03}");
            json!({
                "claim_state": "unclaimed_suggestion", "project_id": "proj-cl", "task_id": id,
                "key": format!("CL-{}", 800 + i), "title": format!("Unrelated ready backlog ticket number {i}"),
                "task_revision": 1, "priority": "normal", "responsible_role": "implementer",
                "reason": "Ready queued ticket with all required prerequisites satisfied.",
                "next_read": {"tool": "task_context", "callable": true, "arguments": {"project_id": "proj-cl", "task_id": id}},
                "action_template": {"tool": "work_claim", "callable": false, "arguments": {"project_id": "proj-cl", "task_id": id}}
            })
        })
        .collect();
    json!({
        "scope": {"project_id": "proj-cl", "explicit_scope": true, "include_suggestions": suggestions > 0, "project_count": 1},
        "counts": {"active_claims": 1, "eligible_suggestions": suggestions},
        "active_claims": [{"claim_state": "active_claim", "project_id": "proj-cl", "task_id": "t-719", "key": "CL-719", "title": "Lightweight startup"}],
        "eligible_suggestions": {"items": items, "has_more": false, "next_cursor": null}
    })
}
