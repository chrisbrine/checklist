use crate::journal::{Intent, receipt};
use checklist_desktop_core::TransportReply;
use serde_json::{Value, json};
use uuid::Uuid;

fn intent(method: &str) -> Intent {
    Intent {
        route: method.into(),
        project: Some("p".into()),
        args: json!({"request_id":"ask"}),
    }
}

#[test]
fn queued_delivery_preserves_only_the_scoped_fields_even_on_old_cached_successes() {
    let id = Uuid::new_v4();
    let raw = json!({"id":Uuid::new_v4(),"project_id":"p","delivery_status":"queued",
        "body":"private","native_push":{},"deliveries":[{"id":Uuid::new_v4(),"state":"queued",
        "recipient_session_id":"a","payload":"private"}]});
    let intent = intent("message_send");
    let reply = TransportReply {
        status: 200,
        etag: None,
        content_type: "application/json".into(),
        body: Some(
            json!({"command_id":id,"proof_kind":"owner_device","result":raw,"status":"succeeded"})
                .to_string(),
        ),
    };
    let projected = receipt::cached(&reply, &intent, id).unwrap();
    let text = projected.body.as_deref().unwrap();
    assert!(!text.contains("private") && !text.contains("native_push"));
    let page: Value = serde_json::from_str(text).unwrap();
    assert_eq!(page["result"]["message_id"], raw["id"]);
    assert_eq!(
        page["result"]["deliveries"][0]["id"],
        raw["deliveries"][0]["id"]
    );
    assert_eq!(receipt::cached(&projected, &intent, id).unwrap(), projected);
    assert!(receipt::cached(&reply, &intent, Uuid::new_v4()).is_err());
    let mut invalid = raw;
    invalid["deliveries"][0]["state"] = json!("acknowledged");
    assert!(receipt::project(&intent, invalid, id).is_err());
}

#[test]
fn request_receipts_check_identity_state_and_project_on_every_path() {
    let id = Uuid::new_v4();
    for (method, state) in [
        ("human_request_answer", "answered"),
        ("human_request_cancel", "canceled"),
        ("human_request_snooze", "pending"),
    ] {
        let action = intent(method);
        let mut record = json!({"project_id":"p","id":"ask","revision":2,"owner_snoozed":false,
            "state":state,"form":{"secret":"private"}});
        let result = receipt::project(&action, record.clone(), id).unwrap();
        assert_eq!(
            result,
            json!({"project_id":"p","request_id":"ask","revision":"2","owner_snoozed":false,"state":state})
        );
        for field in ["project_id", "id", "state"] {
            let old = record[field].take();
            record[field] = json!("wrong");
            assert!(receipt::project(&action, record.clone(), id).is_err());
            record[field] = old;
        }
    }
}
