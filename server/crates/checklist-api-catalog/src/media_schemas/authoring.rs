use super::{SchemaBuilder, schema_fields, schema_nonblank, schema_revision};
use checklist_domain::media_authoring::MAX_MEDIA_CURSOR_BYTES;
use serde_json::{Value, json};

/// `(name, read_only)` for every worker-enabled media authoring method.
pub const WORKER_METHODS: &[(&str, bool)] = &[
    ("media_type_create", false),
    ("media_type_revise", false),
    ("media_type_adopt", false),
    ("media_type_adopt_starter", false),
    ("media_type_retire", false),
    ("media_type_restore", false),
    ("media_round_create", false),
    ("media_round_link_task", false),
    ("media_round_cancel", false),
    ("media_round_archive", false),
    ("media_item_link_task", false),
    ("media_type_get", true),
    ("media_type_list", true),
    ("media_round_get", true),
    ("media_round_list", true),
];

pub fn worker_tools() -> impl Iterator<Item = (&'static str, bool, Value)> {
    WORKER_METHODS
        .iter()
        .copied()
        .map(|(name, read)| (name, read, schema(name, read)))
}

pub fn schema(method: &str, read: bool) -> Value {
    let mut b = SchemaBuilder::new();
    b.field("project_id", schema_nonblank(4000), true);
    if !read {
        b.field(
            "command_id",
            json!({"type":"string","format":"uuid","minLength":1,"maxLength":100}),
            true,
        );
    }
    if method.starts_with("media_type_") {
        type_fields(method, &mut b);
    } else {
        round_fields(method, &mut b);
    }
    b.finish()
}

fn type_fields(method: &str, b: &mut SchemaBuilder) {
    let id = schema_nonblank(4000);
    match method {
        "media_type_list" => (),
        "media_type_get" => b.field("type_id", id, true),
        "media_type_create" | "media_type_revise" => {
            if method == "media_type_revise" {
                schema_fields!(b, "type_id" => (id, true), "expected_revision" => (schema_revision(), true));
            }
            schema_fields!(b,
                "title" => (schema_nonblank(256), method == "media_type_create"),
                "schema" => (json!({"type":"object","maxProperties":64}), false),
                "rubric" => (schema_nonblank(16_000), false),
            );
        }
        "media_type_adopt" | "media_type_retire" | "media_type_restore" => {
            schema_fields!(b, "type_id" => (id.clone(), true), "expected_revision" => (schema_revision(), true));
            if method == "media_type_adopt" {
                schema_fields!(b,
                    "type_revision_id" => (id, true),
                    "observed_type_token" => (schema_nonblank(65_536), true),
                );
            }
        }
        "media_type_adopt_starter" => schema_fields!(b,
            "starter" => (schema_nonblank(256), true),
            "expected_revision" => (schema_revision(), true),
            "title" => (schema_nonblank(256), false),
        ),
        _ => unreachable!("only type methods can supply type fields"),
    }
}

fn round_fields(method: &str, b: &mut SchemaBuilder) {
    let id = schema_nonblank(4000);
    match method {
        "media_round_create" => schema_fields!(b,
            "type_id" => (id.clone(), true),
            "title" => (schema_nonblank(2000), true),
            "task_id" => (id, false),
        ),
        "media_round_link_task" | "media_item_link_task" => {
            schema_fields!(b,
                "round_id" => (id.clone(), true),
                "expected_revision" => (schema_revision(), true),
                "task_id" => (json!({"oneOf":[id.clone(),{"type":"null"}]}), true),
            );
            if method == "media_item_link_task" {
                b.field("item_id", id, true);
            }
        }
        "media_round_cancel" | "media_round_archive" => {
            schema_fields!(b, "round_id" => (id, true), "expected_revision" => (schema_revision(), true));
            if method == "media_round_cancel" {
                b.field("reason", schema_nonblank(4000), true);
            }
        }
        "media_round_get" | "media_round_list" => {
            let default = if method == "media_round_get" { 100 } else { 50 };
            schema_fields!(b,
                "limit" => (json!({"type":"integer","minimum":1,"maximum":100,"default":default}), false),
                "cursor" => (schema_nonblank(MAX_MEDIA_CURSOR_BYTES), false),
            );
            if method == "media_round_get" {
                b.field("round_id", id, true);
            } else {
                schema_fields!(b,
                    "task_id" => (id, false),
                    "state" => (json!({"type":"array","minItems":1,"maxItems":5,
                        "items":{"type":"string","enum":checklist_domain::media_authoring::ROUND_STATES}}), false),
                );
            }
        }
        _ => unreachable!("only worker-enabled methods can supply MCP schemas"),
    }
}
