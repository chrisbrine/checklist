use super::{
    SchemaBuilder, collect_worker_tools, schema_digest, schema_fields, schema_string, schema_uuid,
};
use checklist_domain::media_decisions::{METHODS, Method};
use serde_json::{Value, json};

fn decision_schema(method: Method) -> Value {
    use Method::*;
    let (id, revision, digest, reason) = (
        schema_string(512),
        json!({"type":"integer","minimum":1}),
        schema_digest(),
        schema_string(4000),
    );
    let mut b = SchemaBuilder::new();
    let round_key = if method == RoundSuccessor {
        "source_round_id"
    } else {
        "round_id"
    };
    schema_fields!(b, "project_id" => (id.clone(), true), round_key => (id.clone(), true));
    if !method.read() {
        b.field("command_id", schema_uuid(), true);
        if method != DismissSuggestion {
            b.field("expected_revision", revision.clone(), true);
        }
    }
    if matches!(
        method,
        Suggest | FollowUp | ReworkCreate | RoundFinish | RoundSuccessor
    ) {
        let need_manifest = method != Suggest;
        schema_fields!(b,
            "observed_context_token" => (id.clone(), true),
            "manifest_id" => (id.clone(), need_manifest),
            "manifest_digest" => (digest.clone(), need_manifest),
        );
    }
    if matches!(method, Suggest | FollowUp | ReworkCreate | ReworkPreview) {
        b.field(
            "items",
            decision_items(method, &id, revision, &digest),
            true,
        );
    }
    decision_fields(method, id, digest, reason, &mut b);
    let mut schema = b.finish();
    if method == FollowUp {
        schema["oneOf"] = json!([{"required":["task_id"]},{"required":["reason"]}]);
    }
    schema
}

pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    collect_worker_tools(METHODS, Method::worker, decision_schema)
}

fn decision_items(method: Method, id: &Value, revision: Value, digest: &Value) -> Value {
    use Method::*;
    let mut b = SchemaBuilder::new();
    b.field("item_id", id.clone(), true);
    if method != ReworkPreview {
        b.field("expected_revision", revision, true);
        if method == Suggest {
            schema_fields!(b,
                "target_id" => (id.clone(), true),
                "review_basis_signature" => (digest.clone(), true),
                "winner_id" => (id.clone(), false),
                "none_fit" => (json!({"type":"boolean"}), false),
            );
        } else {
            b.field("decision_id", id.clone(), true);
        }
    }
    json!({"type":"array","minItems":1,"maxItems":200,"items":b.finish()})
}

fn decision_fields(method: Method, id: Value, digest: Value, reason: Value, b: &mut SchemaBuilder) {
    use Method::*;
    match method {
        FollowUp => {
            b.field("task_id", id, false);
            b.field("reason", reason, false);
        }
        ReworkCreate | ReworkPreview => {
            b.field("epic_id", id, true);
            if method == ReworkCreate {
                b.field("preview_digest", digest, true);
            }
        }
        RoundSuccessor => {
            b.field("title", schema_string(2000), true);
            b.field("items", json!({"type":"array","minItems":1,"items":{
                "type":"object","additionalProperties":false,"required":["item_id"],
                "properties":{"item_id":id,"carry_decision_id":{"type":["string","null"],"minLength":1,"maxLength":512}}
            }}), true);
        }
        RoundDelete => b.field("reason", reason, true),
        DecisionList | DeletionGet => {
            let max = if method == DecisionList { 100 } else { 200 };
            b.field("cursor", id, false);
            b.field("limit", json!({"type":"integer","minimum":1,"maximum":max}), false);
        }
        Suggest => {
            for (k, v, req) in [
                ("disposition", json!({"enum":["accepted","needs_look","changes_requested","excluded"]}), true),
                ("source", json!({"enum":["agent","check"]}), false),
                ("winner_id", id, false),
                ("none_fit", json!({"type":"boolean"}), false),
                ("note", reason.clone(), false),
                ("no_follow_up_reason", reason, false),
            ] {
                b.field(k, v, req);
            }
        }
        _ => (),
    }
}
