use checklist_domain::media_authoring::MAX_MEDIA_CURSOR_BYTES;
use serde_json::{Map, Value, json};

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
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut field = |name: String, shape, mandatory| {
        properties.insert(name.clone(), shape);
        if mandatory {
            required.push(name);
        }
    };
    field("project_id".to_owned(), id(), true);
    if !read {
        field(
            "command_id".to_owned(),
            json!({"type":"string","format":"uuid","minLength":1,"maxLength":100}),
            true,
        );
    }
    let mut add = |name: &str, shape: Value, mandatory| field(name.to_owned(), shape, mandatory);
    match method {
        "media_type_list"
        | "media_type_get"
        | "media_type_create"
        | "media_type_revise"
        | "media_type_adopt"
        | "media_type_retire"
        | "media_type_restore"
        | "media_type_adopt_starter" => type_fields(method, &mut add),
        _ => round_fields(method, &mut add),
    }
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn text(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max,"pattern":"\\S"})
}

fn id() -> Value {
    text(4000)
}

fn revision() -> Value {
    json!({"type":"integer","minimum":1,"maximum":9_007_199_254_740_991_i64})
}

fn type_fields(method: &str, add: &mut impl FnMut(&str, Value, bool)) {
    match method {
        "media_type_list" => (),
        "media_type_get" => add("type_id", id(), true),
        "media_type_create" | "media_type_revise" => {
            if method == "media_type_revise" {
                add("type_id", id(), true);
                add("expected_revision", revision(), true);
            }
            add("title", text(256), method == "media_type_create");
            add("schema", json!({"type":"object","maxProperties":64}), false);
            add("rubric", text(16_000), false);
        }
        "media_type_adopt" | "media_type_retire" | "media_type_restore" => {
            add("type_id", id(), true);
            add("expected_revision", revision(), true);
            if method == "media_type_adopt" {
                add("type_revision_id", id(), true);
                add("observed_type_token", text(65_536), true);
            }
        }
        "media_type_adopt_starter" => {
            add("starter", text(256), true);
            add("expected_revision", revision(), true);
            add("title", text(256), false);
        }
        _ => unreachable!("only type methods can supply type fields"),
    }
}

fn round_fields(method: &str, add: &mut impl FnMut(&str, Value, bool)) {
    let limit = |default| json!({"type":"integer","minimum":1,"maximum":100,"default":default});
    match method {
        "media_round_create" => {
            add("type_id", id(), true);
            add("title", text(2000), true);
            add("task_id", id(), false);
        }
        "media_round_link_task" | "media_item_link_task" => {
            add("round_id", id(), true);
            add("expected_revision", revision(), true);
            add("task_id", json!({"oneOf":[id(),{"type":"null"}]}), true);
            if method == "media_item_link_task" {
                add("item_id", id(), true);
            }
        }
        "media_round_cancel" | "media_round_archive" => {
            add("round_id", id(), true);
            add("expected_revision", revision(), true);
            if method == "media_round_cancel" {
                add("reason", text(4000), true);
            }
        }
        "media_round_get" | "media_round_list" => {
            add(
                "limit",
                limit(if method == "media_round_get" { 100 } else { 50 }),
                false,
            );
            add("cursor", text(MAX_MEDIA_CURSOR_BYTES), false);
            if method == "media_round_get" {
                add("round_id", id(), true);
            } else {
                add("task_id", id(), false);
                add(
                    "state",
                    json!({"type":"array","minItems":1,"maxItems":5,
                    "items":{"type":"string","enum":checklist_domain::media_authoring::ROUND_STATES}}),
                    false,
                );
            }
        }
        _ => unreachable!("only worker-enabled methods can supply MCP schemas"),
    }
}
