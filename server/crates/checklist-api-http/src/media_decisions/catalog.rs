use checklist_store::media_decisions::{METHODS, Method};
use serde_json::{Map, Value, json};

pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    METHODS
        .iter()
        .copied()
        .filter(|method| method.worker())
        .map(|method| (method, schema(method)))
}

fn schema(method: Method) -> Value {
    use Method::*;
    let id = json!({"type":"string","minLength":1,"maxLength":512});
    let revision = json!({"type":"integer","minimum":1});
    let digest = json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
    let reason = json!({"type":"string","minLength":1,"maxLength":4000});
    let mut required = Vec::new();
    let mut props = Map::new();
    let mut field = |name: &str, schema: Value, mandatory: bool| {
        props.insert(name.into(), schema);
        if mandatory {
            required.push(name.to_owned());
        }
    };
    let round_key = if method == RoundSuccessor {
        "source_round_id"
    } else {
        "round_id"
    };
    for name in ["project_id", round_key] {
        field(name, id.clone(), true);
    }
    if !method.read() {
        field("command_id", json!({"type":"string","format":"uuid"}), true);
    }
    if !method.read() && method != DismissSuggestion {
        field("expected_revision", revision.clone(), true);
    }
    if matches!(
        method,
        Suggest | FollowUp | ReworkCreate | RoundFinish | RoundSuccessor
    ) {
        field("observed_context_token", id.clone(), true);
        field("manifest_id", id.clone(), method != Suggest);
        field("manifest_digest", digest.clone(), method != Suggest);
    }
    if matches!(method, Suggest | FollowUp | ReworkCreate | ReworkPreview) {
        field(
            "items",
            decision_items(method, &id, revision, &digest),
            true,
        );
    }
    decision_fields(method, id, digest, reason, &mut field);
    let mut schema = json!({"type":"object","additionalProperties":false,"properties":props,"required":required});
    if method == FollowUp {
        schema["oneOf"] = json!([{"required":["task_id"]},{"required":["reason"]}]);
    }
    schema
}

fn decision_items(method: Method, id: &Value, revision: Value, digest: &Value) -> Value {
    use Method::*;
    let mut item = json!({"type":"object","additionalProperties":false,
        "properties":{"item_id":id},"required":["item_id"]});
    if method != ReworkPreview {
        item["properties"]["expected_revision"] = revision;
        item["required"]
            .as_array_mut()
            .expect("array")
            .push(json!("expected_revision"));
        if method == Suggest {
            item["properties"]["target_id"] = id.clone();
            item["properties"]["review_basis_signature"] = digest.clone();
            item["properties"]["winner_id"] = id.clone();
            item["properties"]["none_fit"] = json!({"type":"boolean"});
            item["required"]
                .as_array_mut()
                .expect("array")
                .extend([json!("target_id"), json!("review_basis_signature")]);
        } else {
            item["properties"]["decision_id"] = id.clone();
            item["required"]
                .as_array_mut()
                .expect("array")
                .push(json!("decision_id"));
        }
    }
    json!({"type":"array","minItems":1,"maxItems":200,"items":item})
}

fn decision_fields(
    method: Method,
    id: Value,
    digest: Value,
    reason: Value,
    field: &mut impl FnMut(&str, Value, bool),
) {
    use Method::*;
    match method {
        FollowUp => {
            field("task_id", id.clone(), false);
            field("reason", reason.clone(), false);
        }
        ReworkCreate | ReworkPreview => {
            field("epic_id", id.clone(), true);
            if method == ReworkCreate {
                field("preview_digest", digest, true);
            }
        }
        RoundSuccessor => {
            field(
                "title",
                json!({"type":"string","minLength":1,"maxLength":2000}),
                true,
            );
            field(
                "items",
                json!({"type":"array","minItems":1,"items":{
                    "type":"object","additionalProperties":false,"required":["item_id"],
                    "properties":{"item_id":id,"carry_decision_id":{"type":["string","null"],"minLength":1,"maxLength":512}}
                }}),
                true,
            );
        }
        RoundDelete => field("reason", reason.clone(), true),
        DecisionList | DeletionGet => {
            field("cursor", id.clone(), false);
            field(
                "limit",
                json!({"type":"integer","minimum":1,"maximum":if method==DecisionList {100}else{200}}),
                false,
            );
        }
        Suggest => {
            field(
                "disposition",
                json!({"enum":["accepted","needs_look","changes_requested","excluded"]}),
                true,
            );
            field("source", json!({"enum":["agent","check"]}), false);
            field("winner_id", id, false);
            field("none_fit", json!({"type":"boolean"}), false);
            field("note", reason.clone(), false);
            field("no_follow_up_reason", reason, false);
        }
        _ => (),
    }
}
