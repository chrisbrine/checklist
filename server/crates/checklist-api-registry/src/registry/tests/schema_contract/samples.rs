use super::*;
use std::sync::OnceLock;

type FieldSamples = &'static [(&'static str, &'static str)];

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
    (&["media_intake_preview"], &[("text", "Example")]),
    (&["media_round_publish"], &[("items", "")]),
    (&["human_request_create"], &[("questions", "")]),
    (
        &["work_health_respond"],
        &[("progress", "Fixture progress")],
    ),
    (&["project_icon_import"], &[("staged_upload", "")]),
    (&["message_send", "task_get"], &[("task_id", TICKET)]),
    (&["media_follow_up_record"], &[("reason", "Fixture")]),
    (
        &["triage_edit", "triage_transition"],
        &[("triage_id", TRIAGE)],
    ),
];

// Keep exercising optional fields after checking the actual minimum on
// routes with gaps recorded in CL-600 and CL-603.
const LEGACY_FIXTURES: &[(&[&str], FieldSamples)] = &[
    (
        &["policy_acknowledge"],
        &[
            ("attempt_id", ""),
            ("claim_token", ""),
            ("reason", "Fixture"),
        ],
    ),
    (
        &["task_edit"],
        &[
            ("task_id", TICKET),
            ("patch", ""),
            ("expected_revision", ""),
        ],
    ),
    (
        &[
            "project_archive",
            "project_edit",
            "project_settings_save",
            "policy_apply",
        ],
        &[("expected_revision", "")],
    ),
];

pub(super) fn alternatives(name: &str) -> FieldSamples {
    fields_for(name, ALTERNATIVES)
}

pub(super) fn legacy_fixture(name: &str) -> FieldSamples {
    fields_for(name, LEGACY_FIXTURES)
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
    if let Some(value) = samples[name]
        .get(field)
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
    match schema["type"].as_str() {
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
        ("ticket_cleanup_receipts", "section") => args["receipt_id"] = json!(Uuid::new_v4()),
        ("storage_missing_settle", "authority_record_id") => {
            args["family"] = json!("source_capture")
        }
        _ => {}
    }
    args[field] = example(name, field, schema);
}

const REPLACED: &[(&str, &[&str], &str)] = &[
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
    "status_retire":{"remap_target_status_id":"schema-ready"},
    "status_edit":{"category":"queued"},
    "attachment_add":{"mode":"managed"},
    "attachment_update":{"action":"describe"},
    "storage_missing_settle":{"family":"attachment_original","relative_path":"attachments/fixture"},
    "message_send":{"kind":"note"},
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
    "triage_transition":{"action":"queue","group_id":"schema-triage","target_status_id":"schema-ready"},
    "work_recover":{"action":"mark_uncertain"},
    "policy_propose":{"mode":"future_attempts"},
    "policy_preview":{"mode":"future_attempts"},
    "policy_apply":{"mode":"future_attempts"}
}"#;
