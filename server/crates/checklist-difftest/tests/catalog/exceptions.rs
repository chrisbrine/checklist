use super::{CatalogDifference, project_wire::WIRE as PROJECT};
use checklist_domain::catalog_rules::{LIFTED_RULES, TOP_LEVEL_COMBINATORS};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const ADMISSION: &str = "docs/server/api.md:175–181, 194–216";
const EVIDENCE_MANIFEST: &str = "docs/mcp-contract.md:417";
pub(super) const BROKER_COMMAND_ID: &str = "Omit for a new command so the broker can obtain a server-issued ID. Reuse the original ID with the same input to recover a prior command.";
const LEGACY_COMMAND_ID: &str = "A new random UUID for each distinct command. Reuse the same UUID only to retry the same command with the same input.";
const LEGACY_MEDIA_COMMAND_ID: &str = "Use a new random UUID for a distinct command; retry the identical input with its original UUID.";

pub(super) fn reason(
    scope: &str,
    (tool, field, swift, rust): &CatalogDifference<'_>,
    definition: Option<&Value>,
) -> Option<&'static str> {
    if field.is_empty() && swift.is_some() && rust.is_none() {
        return omitted_tool(scope, tool);
    }
    if connected(scope)
        && field == "/annotations/readOnlyHint"
        && *swift == Some(&Value::Bool(true))
        && *rust == Some(&Value::Bool(false))
        && broker_admitted(definition)
        && let Some(contract) = admitted_preview(tool)
    {
        return Some(contract);
    }
    if field == "/inputSchema/required"
        && let Some(contract) = required_difference(*swift, *rust, broker_admitted(definition))
    {
        return Some(contract);
    }
    if field == "/inputSchema/properties/command_id/description"
        && (swift.is_none()
            || connected(scope)
                && matches!(
                    swift.and_then(Value::as_str),
                    Some(LEGACY_COMMAND_ID | LEGACY_MEDIA_COMMAND_ID)
                ))
        && rust.and_then(Value::as_str) == Some(BROKER_COMMAND_ID)
        && broker_admitted(definition)
    {
        return Some(ADMISSION);
    }
    if let Some(contract) = lifted(&(*tool, field.clone(), *swift, *rust)) {
        return Some(contract);
    }
    WIRE.iter().chain(PROJECT).find_map(|rule| {
        (rule
            .scope
            .map_or_else(|| connected(scope), |expected| expected == scope)
            && rule.tool == *tool
            && rule.field == field
            && field_matches(rule.swift, *swift)
            && field_matches(rule.rust, *rust))
        .then_some(rule.contract)
    })
}

#[test]
fn catalog_exceptions_match_broker_command_id_text() {
    let definition = json!({
        "annotations":{"readOnlyHint":false},
        "inputSchema":{"properties":{"command_id":{"format":"uuid"}},"required":["project_id"]}
    });
    let old = json!(LEGACY_COMMAND_ID);
    let media = json!(LEGACY_MEDIA_COMMAND_ID);
    let new = json!(BROKER_COMMAND_ID);
    let drift = json!("Use any ID.");
    for (previous, expected) in [
        (None, Some(ADMISSION)),
        (Some(&old), Some(ADMISSION)),
        (Some(&media), Some(ADMISSION)),
        (Some(&drift), None),
    ] {
        let difference = (
            "message_send",
            "/inputSchema/properties/command_id/description".into(),
            previous,
            Some(&new),
        );
        assert_eq!(reason("enrolled", &difference, Some(&definition)), expected);
    }
}

fn field_matches(encoded: &str, actual: Option<&Value>) -> bool {
    let expected = (!encoded.trim().is_empty())
        .then(|| serde_json::from_str(encoded).expect("valid exception JSON"));
    actual == expected.as_ref()
}

fn connected(scope: &str) -> bool {
    matches!(scope, "enrolled" | "reviewer" | "combined")
}

fn admitted_preview(tool: &str) -> Option<&'static str> {
    match tool {
        "attachment_cleanup_preview" => Some("docs/server/api.md:194–207, 676"),
        "attachment_read" => Some("docs/server/api.md:194–207, 682"),
        "backup_incomplete_preview" => Some("docs/server/api.md:194–207, 687"),
        "import_preview" => Some("docs/server/api.md:194–207, 705"),
        _ => None,
    }
}

fn omitted_tool(scope: &str, tool: &str) -> Option<&'static str> {
    if !connected(scope) {
        return None;
    }
    match tool {
        "project_create" => Some("docs/server/api.md:554–569, 1015"),
        "session_register" => Some("docs/server/api.md:654 and docs/server/auth.md:169–174"),
        "source_review_execute" => Some("docs/server/api.md:697–698, 957–986"),
        "triage_orchestrate" => Some("docs/server/api.md:1051 and docs/server/ui.md:370–372"),
        _ if scope == "enrolled" && REVIEWER_WRITES.contains(&tool) => {
            Some("docs/mcp-contract.md:169–175, 346–351, 435–436")
        }
        _ if scope == "reviewer" => reviewer_omission(tool),
        _ => None,
    }
}

fn reviewer_omission(tool: &str) -> Option<&'static str> {
    [
        (ASSISTANT_ROUTES, "docs/server/api.md:581–586, 621–628"),
        (STORAGE_ADMIN, "docs/server/ui.md:374–378, 388–390"),
        (
            IMPLEMENTATION_AND_ADMIN,
            "docs/mcp-contract.md:166–175, 342–349, 1035–1048",
        ),
        (WORKER_MEDIA, "docs/mcp-contract.md:883–891, 901–917"),
    ]
    .into_iter()
    .find_map(|(names, contract)| names.contains(&tool).then_some(contract))
}

fn broker_admitted(definition: Option<&Value>) -> bool {
    definition.is_some_and(|tool| {
        tool["annotations"]["readOnlyHint"] == false
            && tool["inputSchema"]["properties"]["command_id"]["format"] == "uuid"
            && tool["inputSchema"]["required"]
                .as_array()
                .is_some_and(|fields| !fields.iter().any(|field| field == "command_id"))
    })
}

fn required_difference(
    swift: Option<&Value>,
    rust: Option<&Value>,
    admitted: bool,
) -> Option<&'static str> {
    let mut old = required_keys(swift?)?;
    let new = required_keys(rust?)?;
    if old == new {
        Some("docs/server/difftest.md:97–105")
    } else if admitted && old.remove("command_id") && old == new {
        Some(ADMISSION)
    } else {
        None
    }
}

fn required_keys(array: &Value) -> Option<BTreeSet<&str>> {
    let values = array.as_array()?;
    let keys: BTreeSet<_> = values.iter().map(Value::as_str).collect::<Option<_>>()?;
    (keys.len() == values.len()).then_some(keys)
}

fn lifted((tool, field, swift, rust): &CatalogDifference<'_>) -> Option<&'static str> {
    let (_, rule) = LIFTED_RULES.iter().find(|(name, _)| name == tool)?;
    let key = field.strip_prefix("/inputSchema/").unwrap_or_default();
    let removed = rust.is_none() && swift.is_some() && TOP_LEVEL_COMBINATORS.contains(&key);
    let text = |value: &Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    let added = text(swift).map(|old| format!("{old} {rule}"));
    (removed || field == "/description" && text(rust) == added && added.is_some())
        .then_some("docs/server/api.md:1635–1656")
}

// docs/mcp-contract.md:169–175, 346–351, 435–436.
const REVIEWER_WRITES: &[&str] = &[
    "batch_review_record",
    "review_draft_save",
    "review_evidence_add",
    "review_record",
];

// docs/server/api.md:581–586, 621–628 and docs/server/ui.md:403.
const ASSISTANT_ROUTES: &[&str] = &["agent_message_send", "agent_resolve"];

// docs/mcp-contract.md:1035–1049 and docs/server/ui.md:374–378, 388–390.
const STORAGE_ADMIN: &[&str] = &[
    "archive_storage_settings",
    "attachment_cleanup_preview",
    "attachment_missing_list",
    "attachment_missing_settle",
    "attachment_update",
    "backup_create",
    "backup_incomplete_preview",
    "backup_incomplete_retire",
    "backup_retention_apply_answer",
    "backup_retention_status",
    "cleanup_job_cancel",
    "cleanup_job_get",
    "cleanup_job_list",
    "cleanup_job_retry",
    "diagnostics_summary",
    "storage_missing_list",
    "storage_missing_settle",
    "ticket_cleanup_receipts",
];

// docs/mcp-contract.md:166–175, 342–349, 1035–1048 and docs/server/ui.md:365–386.
const IMPLEMENTATION_AND_ADMIN: &[&str] = &[
    "attachment_add",
    "batch_complete_passing",
    "batch_discard",
    "batch_retriage_remaining",
    "batch_submit",
    "codex_thread_start",
    "direction_waive",
    "epic_create",
    "epic_delete",
    "epic_edit",
    "group_membership",
    "human_request_snooze",
    "import_commit",
    "import_preview",
    "import_receipt_get",
    "import_rollback",
    "orchestrator_designation_apply_answer",
    "policy_apply",
    "policy_preview",
    "policy_propose",
    "project_archive",
    "project_edit",
    "project_icon_clear",
    "project_icon_import",
    "project_settings_save",
    "relation_import",
    "release_set_complete",
    "review_draft_submit",
    "review_request",
    "status_create",
    "status_edit",
    "status_retire",
    "tag_create",
    "tag_edit",
    "tag_retire",
    "task_archive",
    "task_bulk_edit",
    "task_bulk_undo",
    "task_complete",
    "task_edit",
    "task_link",
    "task_transition",
    "triage_create",
    "triage_edit",
    "triage_orchestrate",
    "triage_transition",
    "work_child_accept",
    "work_delegate",
    "work_handoff_accept",
    "work_handoff_offer",
    "work_submit",
];

// docs/mcp-contract.md:883–891, 901–917 and docs/server/ui.md:391–400.
const WORKER_MEDIA: &[&str] = &[
    "media_decision_list",
    "media_follow_up_record",
    "media_intake_capture",
    "media_intake_confirm",
    "media_intake_get",
    "media_intake_preview",
    "media_intake_revise",
    "media_item_link_task",
    "media_rework_create",
    "media_rework_preview",
    "media_round_archive",
    "media_round_cancel",
    "media_round_create",
    "media_round_delete",
    "media_round_deletion_get",
    "media_round_finish",
    "media_round_get",
    "media_round_link_task",
    "media_round_list",
    "media_round_publish",
    "media_round_successor",
    "media_suggest",
    "media_type_adopt",
    "media_type_adopt_starter",
    "media_type_create",
    "media_type_get",
    "media_type_list",
    "media_type_restore",
    "media_type_retire",
    "media_type_revise",
];
pub(super) struct WireException {
    scope: Option<&'static str>,
    tool: &'static str,
    field: &'static str,
    swift: &'static str,
    rust: &'static str,
    contract: &'static str,
}

impl WireException {
    pub(super) const fn new(
        scope: Option<&'static str>,
        tool: &'static str,
        field: &'static str,
        swift: &'static str,
        rust: &'static str,
        contract: &'static str,
    ) -> Self {
        Self {
            scope,
            tool,
            field,
            swift,
            rust,
            contract,
        }
    }
}

// A blank encoded value represents an absent field. The JSON literal null
// remains a present value when it occurs.
#[rustfmt::skip]
const WIRE: &[WireException] = &[
    WireException::new(None, "policy_acknowledge", "/description", r####""Policy Acknowledge in the authenticated project scope.""####, r####""Acknowledge the pending policy after a fresh work_checkpoint on the active attempt. After work_takeover, use the replacement attempt ID and claim token.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_claim", "/description", r####""For an automatically returned implementation claim, the exact original holder calls this at the current revision without scopes to pick up a fresh token; other sessions cannot pick it up. Atomically claim one Ready task or exact independent review request. Any eligible AI may claim an unclaimed ticket; an agent planned assignee is only a preference. The claim moves the ticket to Active (implementation) or keeps it in Review (review). To replace a current holder, use work_takeover. A claim refuses with DEPENDENCY_UNSATISFIED while a required prerequisite is not Done; check prerequisite_blockers and pickup_eligible first. Coordinator default: keep at most10 distinct implementation tickets in flight through review/rework until Done or explicit deferral/release; finish an inherited cohort before new pickup. Review finished implementations and complete passing tickets independently before replacements. Explicit project workflow may override this guidance; it is not a server-enforced claim or reviewer-subagent limit. A separate non-contributor reviewer subagent may share the native host/provider; the author and recorded prior/delegated contributor identities cannot review their own work. A ticket is in at most one Triage. When you orchestrate a Triage, your claim moves the ticket into it (from a plan or another orchestrator's Triage); a claim by a session that orchestrates no Triage keeps the ticket in an orchestrated Triage and removes it only from a plan. Orchestrators add a ticket to their own Triage before they hand it out; a helper's claim does not group a ticket, and the claim reply's triage_membership says where the ticket is.""####, r####""For an automatically returned implementation claim, the exact original holder calls this at the current revision without scopes to pick up a fresh token; other sessions cannot pick it up. Atomically claim one Ready task or exact independent review request. If this returns CLAIM_RECOVERY_REQUIRED, use work_takeover with the current ticket revision and a reason to recover your own claim. Any eligible AI may claim an unclaimed ticket; an agent planned assignee is only a preference. The claim moves the ticket to Active (implementation) or keeps it in Review (review). To replace a current holder, use work_takeover. A claim refuses with DEPENDENCY_UNSATISFIED while a required prerequisite is not Done; check prerequisite_blockers and pickup_eligible first. Coordinator default: keep at most10 distinct implementation tickets in flight through review/rework until Done or explicit deferral/release; finish an inherited cohort before new pickup. Review finished implementations and complete passing tickets independently before replacements. Explicit project workflow may override this guidance; it is not a server-enforced claim or reviewer-subagent limit. A separate non-contributor reviewer subagent may share the native host/provider; the author and recorded prior/delegated contributor identities cannot review their own work. A ticket is in at most one Triage. When you orchestrate a Triage, your claim moves the ticket into it (from a plan or another orchestrator's Triage); a claim by a session that orchestrates no Triage keeps the ticket in an orchestrated Triage and removes it only from a plan. Orchestrators add a ticket to their own Triage before they hand it out; a helper's claim does not group a ticket, and the claim reply's triage_membership says where the ticket is. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_submit", "/description", r####""Submit your implementation claim with target-appropriate immutable evidence and acceptance_evidence: one 0-based item entry per acceptance item, each with evidence_refs or a stated limitation. Installed/native observations require a non-contributor check_runner_report attachment for evidence_manifest.installed_build_id; owner observations keep the trusted app path. Uncovered items refuse submission before source capture. Source captures with file scopes stale only for read/write scopes, additional paths and project instruction changes; unscoped and legacy captures retain whole-project staleness; optional evidence_manifest.measures records named upper budgets. A Playtest can supply evidence_manifest.playtest_bundle with exact hashed build, scenario, state_files, screenshots and log references; all join the existing artifact_refs. New builds require newly attached run evidence; the ticket moves to Review with one review request per required gate. Optional final_report stores your final report on this attempt (agent text, shown on the ticket). Submission keeps the ticket in its implementing Triage and records that Triage as its return Triage.""####, r####""If this returns CLAIM_RECOVERY_REQUIRED, use work_takeover to recover your claim, then use the new attempt ID and token. For source evidence, run work_source_capture on the new attempt and submit the new capture ID and SHA-256. Submit your implementation claim with target-appropriate immutable evidence and acceptance_evidence: one 0-based item entry per acceptance item, each with evidence_refs or a stated limitation. Installed/native observations require a non-contributor check_runner_report attachment for evidence_manifest.installed_build_id; owner observations keep the trusted app path. Uncovered items refuse submission before source capture. Source captures with file scopes stale only for read/write scopes, additional paths and project instruction changes; unscoped and legacy captures retain whole-project staleness; optional evidence_manifest.measures records named upper budgets. A Playtest can supply evidence_manifest.playtest_bundle with exact hashed build, scenario, state_files, screenshots and log references; all join the existing artifact_refs. New builds require newly attached run evidence; the ticket moves to Review with one review request per required gate. Optional final_report stores your final report on this attempt (agent text, shown on the ticket). Submission keeps the ticket in its implementing Triage and records that Triage as its return Triage. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_takeover", "/description", r####""Take over a ticket that another session has claimed, without its permission: task_id, the task's expected_revision, a reason and optional file_scopes/lane_scopes (default: the earlier scopes). You need the same eligibility as a claim in that phase (review keeps contributor independence; owner-assigned tickets stay with the owner). The earlier claim and its delegated children end at once, and each earlier holder receives a note with you as the new holder and your reason. Returns your attempt and claim_token. Refused while a service-run source execution is active. Orchestrators add a ticket to their own Triage before they hand it out; a helper's claim does not group a ticket, and the claim reply's triage_membership says where the ticket is.""####, r####""Take over a live claim or recover your own claim after losing its token or reconnecting. Supply task_id, the current expected_revision and a reason. Use file_scopes or lane_scopes to change a different holder's reservations. Recovering your own claim keeps its scopes and planned assignee. It moves the ticket into the Triage you orchestrate, if any. If the new attempt has pending_policy_revision, use work_checkpoint and then policy_acknowledge with the new attempt ID and token before resuming gated work. You need the same eligibility as a claim in that phase (review keeps contributor independence; owner-assigned tickets stay with the owner). The earlier claim and its delegated children end at once, and each eligible earlier holder other than the caller receives a note with you as the new holder and your reason. Returns your attempt and claim_token. Refused while a service-run source execution is active. Orchestrators add a ticket to their own Triage before they hand it out; a helper's claim does not group a ticket, and the claim reply's triage_membership says where the ticket is. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####, "docs/mcp-contract.md#task-and-work-tools"),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/description", r####""Immutable source, artifact or decision evidence. Optional measures record named upper budgets; they are advisory. Playtest tickets can include a hashed playtest_bundle; its files join artifact_refs and bind to the exact build.""####, r####""Required. Immutable artifact, source or decision evidence. kind defaults to source when source_capture is present, otherwise artifact. artifact needs at least one artifact_refs entry {artifact_id, sha256}; artifact_id is the same-ticket attachment ID (acceptance_evidence references name it attachment_id). source needs a capture from this attempt and no decision. For a native capture, supply both source_capture.capture_id and source_capture.sha256 returned by work_source_capture. decision needs decision.text and no artifact_refs or source_capture; only a question ticket, or an owner-assigned ticket whose policy allows human decision evidence, accepts it. installed_build_id is required when acceptance_evidence has an installed or native observation or a check_runner_report. Optional measures record named upper budgets; they are advisory. Playtest tickets can include a hashed playtest_bundle; its files join artifact_refs and bind to the exact build. An INVALID_INPUT refusal names details.field and details.expected.""####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/artifact_refs", r####""####, r####"{"items":{"properties":{"artifact_id":{"maxLength":512,"minLength":1,"pattern":"\\S","type":"string"},"sha256":{"pattern":"^[a-f0-9]{64}$","type":"string"}},"required":["artifact_id","sha256"],"type":"object"},"maxItems":1000,"type":"array"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/checks", r####""####, r####"{"description":"Recorded checks. An acceptance_evidence check reference cites one by name or label; its result must be passed, failed or not_run.","items":{"properties":{"label":{"type":"string"},"name":{"type":"string"},"result":{"type":"string"}},"type":"object"},"maxItems":100,"type":"array"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/decision", r####""####, r####"{"properties":{"text":{"maxLength":64000,"minLength":1,"pattern":"\\S","type":"string"}},"required":["text"],"type":"object"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/installed_build_id/maxLength", r####"4000"####, r####"512"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/kind", r####""####, r####"{"enum":["artifact","source","decision"],"type":"string"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/properties/evidence_manifest/properties/source_capture", r####""####, r####"{"description":"The source capture of this attempt. For a native capture, include the exact SHA-256 returned by work_source_capture. A legacy capture may use its capture ID alone.","properties":{"capture_id":{"maxLength":512,"minLength":1,"pattern":"\\S","type":"string"},"sha256":{"pattern":"^[a-f0-9]{64}$","type":"string"}},"required":["capture_id"],"type":"object"}"####, EVIDENCE_MANIFEST),
    WireException::new(None, "work_submit", "/inputSchema/required", r####"["command_id","project_id"]"####, r####"["project_id","evidence_manifest","command_id"]"####, EVIDENCE_MANIFEST),
    WireException::new(None, "attachment_add", "/inputSchema/properties/staged_upload", "",
        r#"{"format":"uuid","type":"string"}"#,
        "docs/server/api.md:43, 675 and docs/server/objects.md:41–56"),
    WireException::new(None, "project_icon_import", "/inputSchema/properties/staged_upload", "",
        r#"{"format":"uuid","type":"string"}"#,
        "docs/server/api.md:43, 1037 and docs/server/objects.md:41–56"),
    WireException::new(None, "project_icon_import", "/description",
        r#""Import a PNG, JPEG or WebP up to 5 MiB from inside the caller's enrolled workspace. Requires current project revision and allowed agent_rule_changes. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""#,
        r#""Import a still PNG, JPEG or WebP up to 5 MiB and 4,096 pixels per edge. The server stores a metadata-free PNG up to 256 pixels per edge. A verified native broker stages a file inside the caller's enrolled workspace; the server accepts the scoped staged_upload ID. Requires current project revision and allowed agent_rule_changes. Returns command_outcome=accepted with operation_id; use operation_wait or operation_get for the final receipt. Reuse the original command_id for replay.""#,
        "docs/project-customization.md#icons-that-remain-readable-and-portable and docs/mcp-contract.md#remaining-agent-project-commands-cl-135"),
    WireException::new(None, "codex_thread_start", "/description",
        r####""Start a visible ticket conversation in the owner's Codex app through your own Codex host tool codex_app.create_thread, without the owner pressing Send (owner direction, 22 October 2026). Without host_outcome, returns the scoped prompt (host_request) and the composer fallback; nothing starts. After the host call, call again with host_outcome created and the host-returned thread_id, or unavailable, refused or failed with host_detail. Records that exact outcome on the ticket. The new thread attaches itself through connect --task; this command never claims, assigns or attaches, and never starts a model, app-server or CLI runtime. On any outcome other than created, use the returned fallback: the owner presses Send in the prepared composer. Orchestrators add a ticket to their own Triage before they hand it out; a helper's claim does not group a ticket, and the claim reply's triage_membership says where the ticket is.""####,
        r####""Prepare the exact open ticket for one call to your enrolled Codex host's codex_app.create_thread. Preparation returns the scoped host request or the available composer fallback. A verified desktop broker reports the host's actual outcome. The new conversation enrolls and links itself to the ticket. Preparation and the context link acquire no claim or assignment.""####,
        "docs/server/api.md:787–821"),
    WireException::new(None, "command_status", "/description",
        r####""Read this caller's durable long operation (queued/running/succeeded/failed), or original backup-queued write (queued/applied/failed/unknown). Finished states include the original result envelope or actual error. Supply the original command_id and project_id. Queue acceptance is not completion; never replace the original command UUID while waiting.""####,
        r####""Read this caller's durable command receipt by its original command_id in the original project. Read its current state and any original result or error. Queue acceptance does not establish completion. Use exact same-intent replay for claim recovery.""####,
        "docs/server/api.md:309–316"),
    WireException::new(None, "epic_list", "/inputSchema/properties/limit",
        " ", r####"{"minimum": 0, "type": "integer"}"####,
        "docs/mcp-contract.md:426"),
    WireException::new(None, "history_list", "/inputSchema/properties/command_id",
        r####"{"description": "A new random UUID for each distinct command. Reuse the same UUID only to retry the same command with the same input.", "format": "uuid", "maxLength": 4000, "type": "string"}"####,
        " ",
        "docs/mcp-contract.md:183, 312 and docs/server/api.md:648"),
    WireException::new(None, "history_list", "/inputSchema/properties/expected_revision",
        r####"{"minimum": 0, "type": "integer"}"####, " ",
        "docs/mcp-contract.md:312 and docs/server/api.md:648"),
    WireException::new(None, "import_commit", "/description",
        r####""Import Commit in the authenticated project scope. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####,
        r####""Commit the exact staged import preview in the scoped project. Supply the same staged_upload, format and namespace, the current expected_revision and preview_digest. Read the accepted operation for its final receipt. Reuse the original command ID for replay.""####,
        "docs/server/api.md:705–706 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_preview", "/description",
        r####""Import Preview in the authenticated project scope. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####,
        r####""Preview a verified project-scoped staged_upload with its source format, namespace and optional destination Epic. Read the accepted operation for its final preview. Apply the returned digest and original source when committing.""####,
        "docs/server/api.md:705–706 and docs/server/objects.md:261–266"),
    WireException::new(None, "media_intake_preview", "/description",
        r####""Prepare a frozen intake for a Draft round from explicit workspace files, literal text or TSV and finite type-defined metadata mapping. Files are copied and hash-checked during capture; preview publishes and decides nothing. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####,
        r####""Prepare a frozen intake for a Draft round using exactly one of scoped source objects, literal text or TSV. Supply a finite type-defined metadata mapping where needed. Preview publishes and decides nothing. Read the accepted operation for its final plan. Reuse the original command ID for replay. Give exactly one of sources, text or tsv.""####,
        "docs/server/api.md:1095, 1144–1149, 1635–1656 and docs/mcp-contract.md:772–774"),
    WireException::new(None, "media_round_deletion_get", "/description", r####""Read the content-free deletion summary of this project's deleted media round: actor, reason, per-family record counts, byte cleanup receipt and current file outcomes (moved, held or kept with reasons). Pending cleanup is held with pending_cleanup. This read writes nothing and has no agent_rule_changes gate. The original media_round_get remains NOT_FOUND after deletion.""####,
        r####""Read the content-free deletion summary of this project's deleted media round: actor, reason, per-family record counts, byte cleanup receipt and current file outcomes (moved, held or kept with reasons). Pending cleanup is held with pending_cleanup. File outcomes page with limit (default 50, maximum 200) and cursor. Follow next_cursor while has_more is true. This read writes nothing and has no agent_rule_changes gate. The original media_round_get remains NOT_FOUND after deletion.""####, "docs/mcp-contract.md#permanent-media-round-deletion-cl-446"),
    WireException::new(None, "media_round_deletion_get", "/inputSchema/properties/cursor",
        " ", r#"{"type":"string","minLength":1,"maxLength":512}"#, "docs/mcp-contract.md#permanent-media-round-deletion-cl-446"),
    WireException::new(None, "media_round_deletion_get", "/inputSchema/properties/limit",
        " ", r#"{"type":"integer","minimum":1,"maximum":200,"default":50}"#, "docs/mcp-contract.md#permanent-media-round-deletion-cl-446"),
    WireException::new(None, "media_round_publish", "/description",
        r####""Publish exact Draft targets of a round with the round's expected_revision, observed_context_token and, per item, the item revision, Draft target and its publication preview review_basis_signature from media_round_get. The same frozen preview, intake and target checks as the owner's Publish apply; the first publication needs approved project context. Agent callers require allowed agent_rule_changes; owner_only refuses with HUMAN_CHANNEL_REQUIRED. Recorded as an agent action. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####,
        r####""Publish exact Draft targets of a round with its expected_revision and observed_context_token. Supply items with their revisions, exact target IDs and publication preview review basis signatures from media_round_get. The frozen preview, intake, project context and target checks stay in force. Agent callers require allowed agent_rule_changes. Read the accepted operation for its final receipt. Reuse the original command ID for replay.""####,
        "docs/server/api.md:1119, 1133–1142 and docs/server/api.md:1635–1656"),
    WireException::new(None, "operation_get", "/description",
        r####""Read this caller's durable long operation by operation_id and project_id. Returns queued, running, succeeded with the original result envelope, or failed with its error. Acceptance is not completion. Replay only the exact original method, parameters and command_id to reconcile an interrupted operation. Each read of a succeeded work_claim, batch_claim or work_takeover operation issues a fresh claim token and invalidates the token from any earlier read or replay; use the token from the latest read.""####,
        r####""Read this caller's durable operation by operation_id. If you supply a project_id, use the original scoped project. Returns queued, running, succeeded with the original result, or failed with its error. Use exact same-intent replay through the original command for claim recovery.""####,
        "docs/server/api.md:309–316"),
    WireException::new(None, "operation_wait", "/description",
        r####""Wait for a long command that returned command_outcome=accepted, without an operation_get loop. Returns the original command's final reply when the operation succeeds and its error when the operation fails. After wait_seconds (default and maximum 45) it returns the operation with its state and wait.finished=false: call this tool again with the same operation_id; do not send a new command. Other calls of this conversation run during the wait. A wait never cancels the operation. Each final read of a work_claim, batch_claim, work_takeover or work_child_accept operation issues a fresh claim token; use the latest one. Tool descriptions name the commands that can return an operation.""####,
        r####""Wait up to timeout_seconds (at most 45) for this caller's durable operation. If you supply project_id, use the original scoped project. Returns its terminal result or error, or the current state with wait.finished=false. Wait does not cancel the operation. Use exact same-intent replay through the original command for claim recovery.""####,
        "docs/server/api.md:309–316"),
    WireException::new(Some("disconnected"), "service_info", "/description",
        r#""This MCP connection is not bound to a native thread because the host supplied no supported native identity at startup. Codex can identify each tool call with host-authored _meta.threadId; a shell connection does not bind this MCP process.""#,
        r#""Read limited Checklist connection status.""#,
        "docs/server/api.md:542–557 and docs/server/auth.md:296–303"),
    WireException::new(Some("setup"), "service_info", "/description",
        r#""Read limited local service status. PROJECT_SETUP_REQUIRED: This conversation's folder is not a registered Checklist project: <verified-workspace>. Use project_create to create a project for this folder, then continue setup through the full tool set on this connection. Existing checklists are never imported automatically.""#,
        r#""Read limited Checklist status for a verified workspace awaiting project creation.""#,
        "docs/server/api.md:542–557 and docs/mcp-contract.md (scope, authority and retry)"),
    WireException::new(None, "attachment_read", "/inputSchema/properties/object_version",
        " ", r#"{"minimum":1,"type":"integer"}"#,
        "docs/server/api.md:669, 982–987 and docs/server/objects.md:58–67"),
    WireException::new(None, "attachment_read", "/description",
        r####""Read one attachment of this project. representation is metadata (default), preview or original. Whole-file preview and original return an operation; result_expires_at is 24 hours after completion. Each result read rechecks access and original bytes; expiry is ATTACHMENT_READ_EXPIRED and cleanup is explicitly unavailable. File bytes are not journaled. Preview and original return content_base64, at most 8 MiB per file for an agent; a larger file returns FILE_TOO_LARGE with limit_bytes and size_bytes and stays available. To read a larger managed original, pass representation=original with offset and length (at most 8 MiB per range), join the ranges until eof is true and compare them with sha256. Potentially long work returns command_outcome=accepted with operation_id and state immediately; call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line), or read operation_get. Reuse the original command_id for replay.""####,
        r####""Read scoped attachment metadata by default, or lease original or preview bytes. A preview fallback identifies the returned representation as original. Supply its exact object_version to select retained bytes. Offset and length select a range of at most 8 MiB. Container brokers return verified content inline or by workspace path and close the holds. Direct clients get a lease and use attachment_read_release.""####,
        "docs/server/api.md:682 and docs/server/objects.md:58–67"),
    WireException::new(None, "attachment_read", "/inputSchema/required",
        r#"["project_id"]"#, r#"["project_id","attachment_id"]"#,
        "docs/mcp-contract.md:439 and docs/server/api.md:682"),
    WireException::new(None, "review_context", "/inputSchema/required",
        r#"["project_id"]"#, r#"["project_id","review_request_id","task_id","target_manifest_id","gate"]"#,
        "docs/mcp-contract.md (review_context)"),
    WireException::new(None, "attachment_list", "/inputSchema/required",
        r#"["project_id"]"#, r#"["project_id","task_id"]"#,
        "docs/mcp-contract.md:438 and docs/server/api.md:677"),
    WireException::new(None, "source_execution_get", "/inputSchema/required",
        r#"["project_id"]"#, r#"["project_id","execution_id"]"#,
        "docs/server/api.md:710, 714–735"),
    WireException::new(None, "codex_thread_start", "/inputSchema/properties/host_detail",
        r#"{"maxLength":4000,"type":"string"}"#, " ",
        "docs/server/api.md:787–809"),
    WireException::new(None, "codex_thread_start", "/inputSchema/properties/host_outcome",
        r#"{"enum":["created","failed","refused","unavailable"],"type":"string"}"#, " ",
        "docs/server/api.md:787–809"),
    WireException::new(None, "codex_thread_start", "/inputSchema/properties/thread_id",
        r#"{"maxLength":4000,"type":"string"}"#, " ",
        "docs/server/api.md:787–809"),
    WireException::new(None, "codex_thread_start", "/inputSchema/required",
        r#"["command_id","project_id"]"#, r#"["task_id","project_id"]"#,
        "docs/server/api.md:787–809"),
    WireException::new(None, "epic_list", "/inputSchema/properties/cursor",
        " ", r#"{"type":"string"}"#,
        "docs/server/api.md:1006"),
    WireException::new(None, "epic_list", "/inputSchema/properties/epic_id",
        " ", r#"{"type":"string"}"#,
        "docs/server/api.md:1006"),
    WireException::new(None, "import_commit", "/inputSchema/properties/path",
        r#"{"maxLength":4000,"type":"string"}"#, " ",
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_commit", "/inputSchema/properties/staged_upload",
        " ", r#"{"type":"string"}"#,
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_commit", "/inputSchema/required",
        r#"["command_id","project_id"]"#,
        r#"["staged_upload","source_format","source_namespace","expected_revision","preview_digest","project_id"]"#,
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_preview", "/inputSchema/properties/path",
        r#"{"maxLength":4000,"type":"string"}"#, " ",
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_preview", "/inputSchema/properties/staged_upload",
        " ", r#"{"type":"string"}"#,
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "import_preview", "/inputSchema/required",
        r#"["project_id"]"#, r#"["staged_upload","source_format","source_namespace","project_id"]"#,
        "docs/server/api.md:574–577, 691–692 and docs/server/objects.md:261–266"),
    WireException::new(None, "media_intake_preview", "/inputSchema/properties/sources/items/properties/object_id",
        " ", r#"{"format":"uuid","type":"string"}"#,
        "docs/server/api.md:574–577, 1076, 1125–1130"),
    WireException::new(None, "media_intake_preview", "/inputSchema/properties/sources/items/properties/path",
        r#"{"maxLength":4096,"minLength":1,"pattern":"\\S","type":"string"}"#, " ",
        "docs/server/api.md:574–577, 1076, 1125–1130"),
    WireException::new(None, "media_intake_preview", "/inputSchema/properties/sources/items/required",
        r#"["path"]"#, r#"["object_id"]"#,
        "docs/server/api.md:574–577, 1076, 1125–1130"),
    WireException::new(None, "operation_get", "/inputSchema/required",
        r#"["operation_id","project_id"]"#, r#"["operation_id"]"#,
        "docs/server/api.md:310–316"),
    WireException::new(None, "operation_wait", "/inputSchema/required",
        r#"["operation_id","project_id"]"#, r#"["operation_id"]"#,
        "docs/server/api.md:310–316"),
    WireException::new(None, "operation_wait", "/inputSchema/properties/timeout_seconds",
        " ", r#"{"minimum":0,"type":"number","maximum":45}"#,
        "docs/server/api.md:315–316 and docs/mcp-contract.md:294–295"),
    WireException::new(None, "operation_wait", "/inputSchema/properties/wait_seconds",
        r#"{"maximum":45,"minimum":0,"type":"number"}"#, " ",
        "docs/server/api.md:315–316 and docs/mcp-contract.md:294–295"),
    WireException::new(None, "session_inbox", "/inputSchema/required",
        r#"["project_id"]"#, r#"[]"#,
        "docs/server/api.md:401–411"),
];

#[test]
fn catalog_exceptions_do_not_hide_missing_shared_tools() {
    for name in [
        "message_send",
        "task_context",
        "attachment_read",
        "history_list",
    ] {
        let legacy = json!({"name":name});
        let difference = (name, String::new(), Some(&legacy), None);
        for scope in ["enrolled", "reviewer", "combined"] {
            assert_eq!(reason(scope, &difference, None), None, "{scope}/{name}");
        }
    }
}

#[test]
fn catalog_exceptions_apply_only_to_the_approved_role_and_shape() {
    let legacy = json!({"name":"review_record"});
    let omission = ("review_record", String::new(), Some(&legacy), None);
    assert!(reason("enrolled", &omission, None).is_some());
    for scope in ["reviewer", "combined", "setup", "disconnected"] {
        assert_eq!(reason(scope, &omission, None), None, "{scope}");
    }
    let bounded = json!({"type":"number","minimum":0,"maximum":45});
    let unbounded = json!({"type":"number","minimum":0});
    let wait = |value| {
        (
            "operation_wait",
            "/inputSchema/properties/timeout_seconds".into(),
            None,
            Some(value),
        )
    };
    assert!(reason("reviewer", &wait(&bounded), None).is_some());
    assert_eq!(reason("reviewer", &wait(&unbounded), None), None);
    assert_eq!(reason("setup", &wait(&bounded), None), None);
}

#[test]
fn catalog_exceptions_limit_service_info_help_to_its_exact_scope_and_text() {
    for (scope, other) in [("disconnected", "setup"), ("setup", "disconnected")] {
        let rule = WIRE
            .iter()
            .find(|rule| rule.scope == Some(scope) && rule.tool == "service_info")
            .expect("limited discovery comparison");
        let swift = serde_json::from_str(rule.swift).unwrap();
        let rust = serde_json::from_str(rule.rust).unwrap();
        let drift = json!("unrelated help");
        let difference = |value| {
            (
                "service_info",
                "/description".into(),
                Some(&swift),
                Some(value),
            )
        };
        assert!(reason(scope, &difference(&rust), None).is_some());
        assert_eq!(reason(scope, &difference(&drift), None), None);
        for other in [other, "enrolled", "reviewer", "combined"] {
            assert_eq!(reason(other, &difference(&rust), None), None, "{other}");
        }
    }
}

#[test]
fn catalog_exceptions_preserve_scope_and_required_keys_for_admitted_writes() {
    let read = json!({"annotations":{"readOnlyHint":true}});
    let write = json!({"annotations":{"readOnlyHint":false},"inputSchema":{
        "properties":{"command_id":{"format":"uuid"}},"required":["project_id","body"]}});
    let previous = json!(["command_id", "project_id", "body"]);
    let admitted = json!(["project_id", "body"]);
    let missing_scope = json!(["body"]);
    let required = |fields| {
        (
            "message_send",
            "/inputSchema/required".into(),
            Some(&previous),
            Some(fields),
        )
    };
    assert!(reason("reviewer", &required(&admitted), Some(&write)).is_some());
    assert_eq!(reason("reviewer", &required(&admitted), Some(&read)), None);
    assert_eq!(
        reason("reviewer", &required(&missing_scope), Some(&write)),
        None
    );
}
