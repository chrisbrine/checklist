use checklist_domain::media_authoring::MAX_MEDIA_CURSOR_BYTES;
use checklist_store::media_authoring::{METHODS, Method};
use serde_json::{Map, Value, json};

/// Closed worker MCP schemas consumed by the 3I registry. The method table
/// is also the allowlist used by the authenticated HTTP fragment.
pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    METHODS
        .iter()
        .copied()
        .filter(|method| method.worker())
        .map(|method| (method, schema(method)))
}

fn schema(method: Method) -> Value {
    use Method::*;

    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut field = |name: String, shape, mandatory| {
        properties.insert(name.clone(), shape);
        if mandatory {
            required.push(name);
        }
    };
    field("project_id".to_owned(), id(), true);
    if !method.read() {
        field(
            "command_id".to_owned(),
            json!({"type":"string","format":"uuid","minLength":1,"maxLength":100}),
            true,
        );
    }
    let mut add = |name: &str, shape: Value, mandatory| field(name.to_owned(), shape, mandatory);
    match method {
        TypeList | TypeGet | TypeCreate | TypeRevise | TypeAdopt | TypeRetire | TypeRestore
        | TypeAdoptStarter => type_fields(method, &mut add),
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

fn type_fields(method: Method, add: &mut impl FnMut(&str, Value, bool)) {
    use Method::*;
    match method {
        TypeList => (),
        TypeGet => add("type_id", id(), true),
        TypeCreate | TypeRevise => {
            if method == TypeRevise {
                add("type_id", id(), true);
                add("expected_revision", revision(), true);
            }
            add("title", text(256), method == TypeCreate);
            add("schema", json!({"type":"object","maxProperties":64}), false);
            add("rubric", text(16_000), false);
        }
        TypeAdopt | TypeRetire | TypeRestore => {
            add("type_id", id(), true);
            add("expected_revision", revision(), true);
            if method == TypeAdopt {
                add("type_revision_id", id(), true);
                add("observed_type_token", text(65_536), true);
            }
        }
        TypeAdoptStarter => {
            add("starter", text(256), true);
            add("expected_revision", revision(), true);
            add("title", text(256), false);
        }
        _ => unreachable!("only type methods can supply type fields"),
    }
}

fn round_fields(method: Method, add: &mut impl FnMut(&str, Value, bool)) {
    use Method::*;
    let limit = |default| json!({"type":"integer","minimum":1,"maximum":100,"default":default});
    match method {
        RoundCreate => {
            add("type_id", id(), true);
            add("title", text(2000), true);
            add("task_id", id(), false);
        }
        RoundLinkTask | ItemLinkTask => {
            add("round_id", id(), true);
            add("expected_revision", revision(), true);
            add("task_id", json!({"oneOf":[id(),{"type":"null"}]}), true);
            if method == ItemLinkTask {
                add("item_id", id(), true);
            }
        }
        RoundCancel | RoundArchive => {
            add("round_id", id(), true);
            add("expected_revision", revision(), true);
            if method == RoundCancel {
                add("reason", text(4000), true);
            }
        }
        RoundGet | RoundList => {
            add(
                "limit",
                limit(if method == RoundGet { 100 } else { 50 }),
                false,
            );
            add("cursor", text(MAX_MEDIA_CURSOR_BYTES), false);
            if method == RoundGet {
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
