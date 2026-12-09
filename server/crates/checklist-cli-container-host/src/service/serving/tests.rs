use super::*;
use serde_json::json;

#[test]
fn shared_selector_ignores_session_turn_and_argument_ids() {
    let id = Uuid::new_v4().to_string();
    let mut request = json!({"params":{
        "arguments":{"threadId":id},
        "_meta":{"sessionId":id,"turnId":id}
    }});
    assert_eq!(required_thread(&request), Err(Refusal::CodexThreadRequired));
    request["params"]["_meta"]["threadId"] = json!(id);
    assert_eq!(required_thread(&request).unwrap().to_string(), id);
}
