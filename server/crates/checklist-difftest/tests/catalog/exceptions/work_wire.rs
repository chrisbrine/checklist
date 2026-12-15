use super::{EVIDENCE_MANIFEST, REVIEWER_WRITES, WireException, connected, reviewer_omission};
use serde_json::Value;

#[rustfmt::skip]
pub(super) const WIRE: &[WireException] = &[
    WireException::new(None, "work_checkpoint", "/description", r####""Cite ticket and group references as KEY \"Title\" in progress and final_report, with IDs only for tool arguments. Record progress on your active claim. waiting_for_resource names a shared resource (for example an engine lock or a build queue) that the work waits for; the ticket shows the wait, and waiting time does not count as a quiet claim. A checkpoint without it ends the wait. No retry, schedule or model launch is added. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####, r####""Record progress on your active claim. direction_ids cite owner directions on this ticket; a supplied direction_cursor must be the current one from task_context. The completed operation returns checkpoint_id, context and direction_cursor. waiting_for_resource names a shared resource (at most 200 bytes). Omitting it ends the wait. Cite ticket and group references as KEY \"Title\" in progress, with IDs only for tool arguments. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_release", "/description", r####""Release your claim with a reason and optional continuation; the ticket returns to Queued (a review claim returns its request). Optional final_report stores your final report on this attempt. The ticket keeps its Triage membership.""####, r####""Release your claim with a reason. Implementation defaults to queue. Use changes_requested to queue for rework or blocked to move the ticket to Blocked. A review claim uses review and returns its request for pickup when its target is current. The ticket keeps its Triage membership. Optional final_report stores up to 64,000 bytes of agent text on the attempt.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_delegate", "/description", r####""Work Delegate in the authenticated project scope.""####, r####""Offer bounded authority to an enrolled child session. An optional brief (at most 65,536 bytes) accompanies the offer and is retained on the accepted child attempt.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_handoff_accept", "/description", r####""Work Handoff Accept in the authenticated project scope.""####, r####""Accept a handoff offered to this enrolled session. Supply the offer revision as expected_revision to check it before accepting.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/direction_ids/items", r####""####, r####"{"type":"string"}"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/progress/maxLength", r####"4000"####, r####"32000"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_checkpoint", "/inputSchema/properties/waiting_for_resource/maxLength", r####"4000"####, r####"200"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_release", "/inputSchema/properties/continuation/enum", r####""####, r####"["queue","changes_requested","review","blocked"]"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_handoff_accept", "/inputSchema/properties/expected_revision/minimum", r####"0"####, r####"1"####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "policy_acknowledge", "/description", r####""Policy Acknowledge in the authenticated project scope.""####, r####""Acknowledge the pending policy after a fresh work_checkpoint on the active attempt. After work_takeover, use the replacement attempt ID and claim token.""####, "docs/mcp-contract.md#task-and-work-tools"),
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
        (None, Some(_)) if tool == "work_handoff" => {
            Some("docs/mcp-contract.md#task-and-work-tools")
        }
        (Some(_), None) => ALWAYS_OMITTED
            .iter()
            .find_map(|(name, contract)| (*name == tool).then_some(*contract))
            .or_else(|| {
                (scope == "enrolled" && REVIEWER_WRITES.contains(&tool))
                    .then_some("docs/mcp-contract.md:169–175, 346–351, 435–436")
            })
            .or_else(|| {
                (scope == "reviewer")
                    .then(|| reviewer_omission(tool))
                    .flatten()
            }),
        _ => None,
    }
}
