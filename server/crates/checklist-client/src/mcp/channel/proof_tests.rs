use super::*;
use serde_json::json;

#[test]
fn enrolled_channel_refuses_the_reserved_proof_tool() {
    let mut request = json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{
        "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":"from transcript"}
    }});
    let response = reject_after_enrollment(&request).unwrap();
    assert_eq!(response["id"], 19);
    assert_eq!(
        response["result"]["structuredContent"]["error"]["code"],
        "NOT_AUTHORIZED"
    );
    assert!(
        response["result"]["structuredContent"]
            .get("command_id")
            .is_none()
    );
    request["params"]["name"] = json!("message_ack");
    assert!(reject_after_enrollment(&request).is_none());
}
