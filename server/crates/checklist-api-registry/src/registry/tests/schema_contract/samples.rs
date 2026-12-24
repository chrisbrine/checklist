use super::*;
use std::sync::OnceLock;

type FieldSamples = &'static [(&'static str, &'static str)];

/// A policy proposal ID and digest placeholder that the probe replaces with a
/// new live proposal before the call.
pub(super) const LIVE_PROPOSAL: &str = "live-policy-proposal";

/// A council request placeholder that the probe replaces with a live pending
/// council request on the freshly claimed attempt before the call.
pub(super) const LIVE_COUNCIL: &str = "live-council-request";

/// A Triage placeholder that the probe replaces with a newly created Triage
/// at revision 1 so `task_create.expected_triage_revision` leaves `TRIAGE` intact.
pub(super) const LIVE_TRIAGE: &str = "live-triage";

const ALTERNATIVES: &[(&[&str], FieldSamples)] = &[
    (&["agent_resolve"], &[("name", "Fixture")]),
    (&["epic_edit"], &[("epic_id", EPIC)]),
    (
        &["attachment_add"],
        &[
            ("staged_upload", ""),
            ("name", "Fixture.txt"),
            ("expected_sha256", ""),
        ],
    ),
    (&["history_list"], &[("entity", "project")]),
    // Without `archived`, project_archive archives the fixture project.
    (&["project_archive"], &[("archived", "")]),
    (&["policy_apply"], &[("policy", "")]),
    (&["media_intake_preview"], &[("text", "Example")]),
    (&["media_round_publish"], &[("items", "")]),
    (&["human_request_create"], &[("questions", "")]),
    (
        &["work_health_respond"],
        &[("progress", "Fixture progress")],
    ),
    (&["project_icon_import"], &[("staged_upload", "")]),
    (&["message_mentions_prepare", "message_send", "task_get"], &[("task_id", TICKET)]),
    (&["media_follow_up_record"], &[("reason", "Fixture")]),
    // Not published as required: a ticket without an active attempt needs
    // neither. The live claimed ticket does, so the minimal call sends them.
    (&["work_recover"], &[("action", ""), ("reason", "Fixture")]),
    (
        &["triage_edit", "triage_transition"],
        &[("triage_id", TRIAGE)],
    ),
    (&["work_handoff_prepare", "work_resume"], &[("task_id", TICKET)]),
    (&["task_find_related"], &[("title", "Schema fixture ticket")]),
    (&["work_reservations_preview"], &[("triage_id", TRIAGE)]),
    (&["wait_notice_prepare"], &[("source_task_id", TICKET)]),
    (
        &["work_wait_record"],
        &[
            ("waiting_task_id", TICKET),
            ("target_task_id", "schema-other-ticket"),
            ("reason", "Waiting for dependency"),
            ("release_event", "completion"),
            ("responsible_party", ""),
        ],
    ),
];

pub(super) fn alternatives(name: &str) -> FieldSamples {
    fields_for(name, ALTERNATIVES)
}

fn fields_for(name: &str, samples: &[(&[&str], FieldSamples)]) -> FieldSamples {
    samples
        .iter()
        .find_map(|(tools, fields)| tools.contains(&name).then_some(*fields))
        .unwrap_or_default()
}

fn samples() -> &'static Value {
    static SAMPLES: OnceLock<Value> = OnceLock::new();
    SAMPLES.get_or_init(|| serde_json::from_str(SAMPLE_JSON).unwrap())
}

/// A valid value for one published variant, keyed `field.kind`, when its
/// required fields alone do not make one.
pub(super) fn variant_sample(name: &str, variant: &str) -> Option<Value> {
    samples()[name].get(variant).cloned()
}

pub(super) fn example(name: &str, field: &str, schema: &Value) -> Value {
    let samples = samples();
    if let Some(value) = schema.get("const").or_else(|| schema["enum"].get(0)) {
        return value.clone();
    }
    // project_edit and project_settings_save share the project settings fields.
    let group = matches!(name, "project_edit" | "project_settings_save").then_some("project_settings");
    if let Some(value) = samples[name]
        .get(field)
        .or_else(|| group.and_then(|group| samples[group].get(field)))
        .or_else(|| samples["shared"].get(field))
    {
        return value.clone();
    }
    match field {
        "project_id" => json!(PROJECT),
        "task_id" => json!(TICKET),
        "epic_id" | "group_id" => json!(EPIC),
        "command_id" | "operation_id" | "staged_upload" | "original_command_id" => {
            json!(Uuid::new_v4())
        }
        "claim_token" | "preview_sha256" | "expected_sha256" | "manifest_digest"
        | "preview_digest" | "plan_digest" => json!("a".repeat(64)),
        "archive_storage" => json!(checklist_domain::retention_records::ArchivePolicy::default()),
        _ => by_type(schema),
    }
}

fn by_type(schema: &Value) -> Value {
    let kind = schema["type"].as_str().or_else(|| {
        schema["type"]
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null")
    });
    match kind {
        Some("boolean") => json!(false),
        Some("integer" | "number") => json!(schema["minimum"].as_i64().unwrap_or(1).max(1)),
        Some("array") => json!([]),
        Some("object") => json!({}),
        _ => json!("fixture"),
    }
}

pub(super) fn add_optional(name: &str, field: &str, schema: &Value, args: &mut Value) {
    if let Some(replaced) = REPLACED.iter().find_map(|(tool, fields, replaced)| {
        (*tool == name && fields.contains(&field)).then_some(replaced)
    }) {
        args.as_object_mut().unwrap().remove(*replaced);
    }
    match (name, field) {
        ("attachment_read", "offset") => {
            args["representation"] = json!("original");
            args["length"] = json!(1);
        }
        ("attachment_read", "length") => {
            args["representation"] = json!("original");
            args["offset"] = json!(0);
        }
        ("attachment_read", "object_version" | "expected_revision") => {
            args["representation"] = json!("original");
        }
        ("policy_apply", "proposal_id" | "digest") => {
            args["proposal_id"] = json!(LIVE_PROPOSAL);
            args["digest"] = json!(LIVE_PROPOSAL);
        }
        // An agent policy change through project settings needs its reason.
        ("project_settings_save", "policy_proposal_id" | "policy_digest") => {
            args["policy_proposal_id"] = json!(LIVE_PROPOSAL);
            args["policy_digest"] = json!(LIVE_PROPOSAL);
            args["reason"] = json!("Fixture policy");
        }
        ("project_edit" | "project_settings_save", "policy") => {
            args["reason"] = json!("Fixture policy");
        }
        ("ticket_cleanup_receipts", "section") => args["receipt_id"] = json!(Uuid::new_v4()),
        ("storage_missing_settle", "authority_record_id") => {
            args["family"] = json!("source_capture")
        }
        _ => add_communication_optional(name, field, args),
    }
    args[field] = example(name, field, schema);
}

fn add_communication_optional(name: &str, field: &str, args: &mut Value) {
    match (name, field) {
        ("changes_list", "task_id" | "triage_id") => args["project_id"] = json!(PROJECT),
        ("message_send", "expected_reply_from") => args["expects_reply"] = json!(true),
        ("message_send", "expected_reply_action") => args["reply_to"] = json!("fixture-reply"),
        ("session_inbox", "delivery_id" | "message_id") => args["project_id"] = json!(PROJECT),
        ("task_create", "expected_triage_revision") => args["triage_id"] = json!(LIVE_TRIAGE),
        ("work_checkpoint", "supersedes_council") => {
            args["council"] = json!({"profile": "mini"});
        }
        _ => {}
    }
}

const REPLACED: &[(&str, &[&str], &str)] = &[
    ("policy_apply", &["proposal_id", "digest"], "policy"),
    ("agent_resolve", &["agent_profile_id"], "name"),
    ("epic_edit", &["group_id"], "epic_id"),
    ("task_get", &["key"], "task_id"),
    ("triage_edit", &["group_id"], "triage_id"),
    ("triage_transition", &["group_id"], "triage_id"),
    ("triage_transition", &["target_status_id"], "action"),
    ("attachment_add", &["path", "source"], "staged_upload"),
    ("project_icon_import", &["path"], "staged_upload"),
    (
        "history_list",
        &["task_id", "triage_id", "epic_id", "conversation_id"],
        "entity",
    ),
    ("media_follow_up_record", &["task_id"], "reason"),
    ("media_round_publish", &["selection"], "items"),
    ("media_intake_preview", &["sources", "tsv"], "text"),
    ("work_handoff_prepare", &["triage_id"], "task_id"),
    ("work_resume", &["triage_id"], "task_id"),
    ("work_reservations_preview", &["proposals"], "triage_id"),
    ("wait_notice_prepare", &["source_triage_id"], "source_task_id"),
    ("work_wait_record", &["target_triage_id", "target_session_id"], "target_task_id"),
];

const SAMPLE_JSON: &str = r#"{
    "shared": {
        "phase":"implementation","provider":"codex","policy":{"required_gates":["review"]},
        "questions":[{"id":"probe","prompt":"Fixture?"}],"patch":{"title":"Fixture edit"},
        "category":"parked","stage":"acknowledged","verdict":"pass","gate":"review",
        "recipient":{"kind":"session","session_id":"core-a-worker"},"section":"items",
        "row_ids":["fixture-row"],"planned_assignee":"unassigned",
        "expected_revision":1,"settings_revision":1,"policy_revision":1,
        "body":"Catalog probe","name":"Catalog probe","entity":"project",
        "target_session_id":"core-a-reviewer","child_session_id":"core-a-reviewer"
    },
    "batch_prepare":{"triage_id":"schema-triage","tasks":[{"task_id":"schema-other-ticket","expected_revision":1}]},
    "changes_list":{"triage_id":"schema-triage"},
    "project_settings":{"accent":"teal","icon":"checklist","alert_override":"inherit","key_prefix":"CORE",
        "brief":"","pinned_decisions":[],"default_view":{"group_by":"status","order_by":"manual"},
        "capture_defaults":{"enabled_kinds":["work","bug"],"default_kind":"work","starter_overrides":[]},
        "work_health_settings":{"enabled":true,"inactivity_minutes":20,"response_grace_minutes":20},
        "ticket_cleanup":{"closed_days":15,"closed_purge_enabled":true,"done_evidence_enabled":true},
        "mode":"future_attempts"},
    "project_settings_save":{"policy_proposal_id":"live-policy-proposal","policy_digest":"live-policy-proposal"},
    "policy_apply":{"mode":"future_attempts","proposal_id":"live-policy-proposal","digest":"live-policy-proposal"},
    "status_retire":{"remap_target_status_id":"schema-ready"},
    "status_edit":{"category":"queued"},
    "attachment_add":{"mode":"managed"},
    "attachment_update":{"action":"describe"},
    "storage_missing_settle":{"family":"attachment_original","relative_path":"attachments/fixture"},
    "message_mentions_prepare":{"triage_id":"schema-triage"},
    "message_send":{
        "kind":"note",
        "expected_reply_from":{"kind":"role","role":"handler"},
        "expected_reply_from.session":{"kind":"session","session_id":"core-a-reviewer"},
        "expected_reply_from.role":{"kind":"role","role":"handler"},
        "evidence_refs":[{"kind":"attachment","id":"fixture"}],
        "related_task_ids":["schema-ticket"]
    },
    "message_ack":{"reaction":"thumbs_up"},
    "session_update":{"state":"active"},
    "task_create":{"kind":"work"},
    "task_get":{"key":"CORE-0"},
    "media_round_list":{"state":["draft"]},
    "media_intake_preview":{"sources":[{"object_id":"12345678-1234-4123-8123-123456789abc"}]},
    "task_bulk_edit":{"tasks":[{"task_id":"schema-ticket","expected_revision":1}],"changes":{"kind":"archive","action":"archive"},
        "changes.tags":{"kind":"tags","add":["schema-tag"]}},
    "task_bulk_undo":{"tasks":[{"task_id":"schema-ticket","expected_revision":1}]},
    "media_round_successor":{"items":[{"item_id":"fixture-item"}]},
    "media_round_publish":{
        "items":[{"item_id":"fixture-item","target_id":"fixture-target","expected_revision":1,
            "review_basis_signature":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}],
        "selection":{"item_count":1,"digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
    },
    "human_request_create":{"command":{"text":"Review the fixture"}},
    "media_type_create":{"schema":{"schema_version":1,"name":"Fixture type","slots":[{"id":"text","kind":"text","required":true}]}},
    "media_type_revise":{"schema":{"schema_version":1,"name":"Fixture type","slots":[{"id":"text","kind":"text","required":true}]}},
    "triage_edit":{"group_id":"schema-triage"},
    "triage_outcome":{"triage_id":"schema-triage"},
    "triage_overview":{"triage_id":"schema-triage"},
    "triage_parallel_suggest":{"triage_id":"schema-triage","candidate_reviewers":["core-a-reviewer"],"proposed_scopes":[{"task_id":"schema-ticket","file_scopes":[{"path":"src/lib.rs","access":"read"}]}]},
    "triage_transition":{"action":"queue","group_id":"schema-triage","target_status_id":"schema-ready"},
    "wait_notice_prepare":{"source_triage_id":"schema-triage","evidence_refs":[{"kind":"attachment","id":"fixture"}],"wait_ids":["fixture-wait"]},
    "wait_notice_send":{"destination_keys":["ticket:schema-ticket"],"body_overrides":{"ticket:schema-ticket":"Prepared notice update"}},
    "work_checkpoint":{"council":{"profile":"mini"},"handoff":{"summary":"Catalog probe handoff"},"supersedes_council":"live-council-request"},
    "work_handoff_offer":{"handoff_details":{"context_notes":"Prepared handoff"}},
    "work_handoff_prepare":{"triage_id":"schema-triage","summary_overrides":{"summary":"Prepared handoff"}},
    "work_resume":{"triage_id":"schema-triage"},
    "work_reservations_preview":{"proposals":[{"task_id":"schema-ticket","file_scopes":[{"path":"src/lib.rs","access":"read"}]}]},
    "work_wait_list":{"triage_id":"schema-triage","waiter_session_id":"core-a-worker"},
    "work_wait_record":{
        "target_triage_id":"schema-triage",
        "waiter_session_id":"core-a-worker",
        "responsible_party":{"kind":"role","role":"coordinator"},
        "responsible_party.role":{"kind":"role","role":"coordinator"},
        "responsible_party.session":{"kind":"session","session_id":"core-a-reviewer"}
    },
    "work_recover":{"action":"mark_uncertain"},
    "task_find_related":{"body":"Fixture brief","acceptance":["Fixture item"],"keywords":["fixture"],"paths":["src/lib.rs"],"keys":["CORE-0"],"epic_id":"schema-epic","task_id":"schema-ticket"},
    "work_impact_preview":{"paths":["server/crates/checklist-store-native-service/src/lib.rs"],"task_id":"schema-ticket","triage_id":"schema-triage","keywords":["fixture"],"expected_task_revisions":{"schema-ticket":1},"include_completed":true,"limit":10},
    "work_validate":{"operation":"work_submit","payload":{"task_id":"schema-ticket"}},
    "policy_propose":{"mode":"future_attempts"},
    "policy_preview":{"mode":"future_attempts"}
}"#;
