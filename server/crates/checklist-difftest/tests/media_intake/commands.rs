use serde_json::{Value, json};

pub(crate) fn confirm(intake: &Value) -> Value {
    json!({"intake_id":intake["id"],"expected_revision":intake["revision"],"plan_id":intake["plan_id"],
        "plan_digest":intake["plan"]["digest"]})
}

pub(crate) fn capture(intake: &Value, ids: Value) -> Value {
    json!({"intake_id":intake["id"],"expected_revision":intake["revision"],"plan_id":intake["plan_id"],"row_ids":ids})
}

pub(crate) fn publication(preview: &Value) -> Value {
    let items = preview["items"].as_array().unwrap().iter().map(|item| json!({
        "item_id":item["item_id"],"target_id":item["target_id"],"expected_revision":item["expected_revision"],
        "review_basis_signature":item["review_basis_signature"],
    })).collect::<Vec<_>>();
    json!({"round_id":preview["round"]["id"],"expected_revision":preview["round"]["revision"],
        "observed_context_token":preview["round"]["observed_context_token"],"items":items})
}
