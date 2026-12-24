use super::{EVIDENCE_MANIFEST, REVIEWER_WRITES, WireException, connected, reviewer_omission};
use serde_json::Value;

#[rustfmt::skip]
pub(super) const WIRE: &[WireException] = &[
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/direction_ids/items", r####""####, r####"{"type":"string"}"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/progress/maxLength", r####"4000"####, r####"32000"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/waiting_for_resource/maxLength", r####"4000"####, r####"200"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_release", "/inputSchema/properties/continuation/enum", r####""####, r####"["queue","changes_requested","review","blocked"]"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_handoff_accept", "/inputSchema/properties/expected_revision/minimum", r####"0"####, r####"1"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_handoff_offer", "/inputSchema/properties/expected_attempt_revision", r####""####, r####"{"minimum":1,"type":"integer"}"####, "docs/mcp-contract.md#coordinate-parallel-work-cl-t159"),
    WireException::new(None, "work_handoff_offer", "/inputSchema/properties/expected_target_generation", r####""####, r####"{"minimum":1,"type":"integer"}"####, "docs/mcp-contract.md#coordinate-parallel-work-cl-t159"),
    WireException::new(None, "work_handoff_offer", "/inputSchema/properties/handoff_details", r####""####, r####"{"type":"object"}"####, "docs/mcp-contract.md#coordinate-parallel-work-cl-t159"),
    WireException::new(None, "work_handoff_offer", "/inputSchema/properties/summary/maxLength", r####"4000"####, r####"32000"####, "docs/mcp-contract.md#coordinate-parallel-work-cl-t159"),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/description", r####""Immutable source, artifact or decision evidence. Optional measures record named upper budgets; they are advisory. Playtest tickets can include a hashed playtest_bundle; its files join artifact_refs and bind to the exact build.""####, r####""Required. Immutable artifact, source or decision evidence. kind defaults to source when source_capture is present, otherwise artifact. artifact needs at least one artifact_refs entry {artifact_id, sha256}; artifact_id is the same-ticket attachment ID (acceptance_evidence references name it attachment_id). source needs a capture from this attempt and no decision. For a native capture, supply both source_capture.capture_id and source_capture.sha256 returned by work_source_capture. decision needs decision.text and no artifact_refs or source_capture; only a question ticket, or an owner-assigned ticket whose policy allows human decision evidence, accepts it. installed_build_id is required when acceptance_evidence has an installed or native observation or a check_runner_report. Optional measures record named upper budgets; they are advisory. Playtest tickets can include a hashed playtest_bundle; its files join artifact_refs and bind to the exact build. An INVALID_INPUT refusal names details.field and details.expected.""####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/artifact_refs", r####""####, r####"{"items":{"properties":{"artifact_id":{"maxLength":512,"minLength":1,"pattern":"\\S","type":"string"},"sha256":{"pattern":"^[a-f0-9]{64}$","type":"string"}},"required":["artifact_id","sha256"],"type":"object"},"maxItems":1000,"type":"array"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/checks", r####""####, r####"{"description":"Recorded checks. An acceptance_evidence check reference cites one by name or label; its result must be passed, failed or not_run.","items":{"properties":{"label":{"type":"string"},"name":{"type":"string"},"result":{"type":"string"}},"type":"object"},"maxItems":100,"type":"array"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/decision", r####""####, r####"{"properties":{"text":{"maxLength":64000,"minLength":1,"pattern":"\\S","type":"string"}},"required":["text"],"type":"object"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/installed_build_id/maxLength", r####"4000"####, r####"512"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/kind", r####""####, r####"{"enum":["artifact","source","decision"],"type":"string"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/source_capture", r####""####, r####"{"description":"The source capture of this attempt. For a native capture, include the exact SHA-256 returned by work_source_capture. A legacy capture may use its capture ID alone.","properties":{"capture_id":{"maxLength":512,"minLength":1,"pattern":"\\S","type":"string"},"sha256":{"pattern":"^[a-f0-9]{64}$","type":"string"}},"required":["capture_id"],"type":"object"}"####, EVIDENCE_MANIFEST),
];

#[rustfmt::skip]
const ALWAYS_OMITTED: &[(&str, &str)] = &[
    ("agent_message_send", "docs/assistant-plugin.md:3–9 and docs/server/api.md:835–841, 971"),
    ("agent_resolve", "docs/assistant-plugin.md:3–9 and docs/server/api.md:835–841, 972"),
    ("project_create", "docs/server/api.md:554–569, 1015"),
    ("session_register", "docs/server/api.md:654 and docs/server/auth.md:169–174"),
    ("source_review_execute", "docs/server/api.md:697–698, 957–986"),
    ("triage_orchestrate", "docs/server/api.md:1051 and docs/server/ui.md:370–372"),
];

pub(super) fn catalog_membership(
    scope: &str,
    tool: &str,
    swift: Option<&Value>,
    rust: Option<&Value>,
) -> Option<&'static str> {
    if !connected(scope) {
        return None;
    }
    match (swift, rust) {
        (None, Some(_)) if tool == "human_request_get" => Some("docs/mcp-contract.md#human-request-answers-and-reads-cl-709"),
        (None, Some(_)) if matches!(tool, "work_handoff" | "changes_list" | "my_work" | "work_resume" | "triage_overview" | "triage_parallel_suggest" | "triage_outcome" | "wait_notice_prepare" | "wait_notice_send" | "work_handoff_prepare" | "work_reservations_preview" | "work_wait_list" | "work_wait_record") => Some("docs/mcp-contract.md#coordinate-parallel-work-cl-t159"),
        (None, Some(_)) if matches!(tool, "work_submit_prepare" | "review_prepare_assessment" | "work_validate" | "task_find_related" | "work_impact_preview") => Some("docs/mcp-contract.md#task-and-work-tools"),
        (Some(_), None) => ALWAYS_OMITTED.iter().find_map(|(n, c)| (*n == tool).then_some(*c))
            .or_else(|| (scope == "enrolled" && REVIEWER_WRITES.contains(&tool)).then_some("docs/mcp-contract.md:169–175, 346–351, 435–436"))
            .or_else(|| (scope == "reviewer").then(|| reviewer_omission(tool)).flatten()),
        _ => None,
    }
}
