use super::storage::{ORIGIN, create, profile};
use crate::{journal::legacy_mac::migrate, state::State};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_desktop_core::BridgeReply;
use serde_json::{Value, json};
use uuid::Uuid;

fn read(state: &State, key: Value, alias: Value) -> Value {
    let mut reply = BridgeReply::success(Uuid::new_v4(), 1, Default::default());
    let input = json!({"key":key.to_string(),"text":null,"alias":alias});
    crate::drafts::draft(state, &input.to_string(), &mut reply).unwrap();
    reply.data["text"].clone()
}

#[test]
fn scoped_edit_note_and_answer_recover_only_at_compatible_destinations() {
    let (state, _) = create(profile(), ORIGIN);
    let draft = |form: &str, data: Value| json!({"target":{"projectID":"p","form":form},"content":STANDARD.encode(data.to_string())});
    let record = json!({"commands":[],"drafts":[
        draft("ticket-edit:t",json!({"revision":{"project":"p","task":"t","version":2},"original":{"title":"A","brief":""},"content":{"title":"B","brief":""}})),
        draft("strip-note:task:abc", json!({"body":" Note "})),
        draft("request:xyz",json!({"text":["f","Answer"],"explanation":"Why"}))
    ]});
    migrate(&state, || Ok(serde_json::to_vec(&record)?)).unwrap();
    let scope = json!(["p", "t"]).to_string();
    let edit = |version| {
        read(
            &state,
            json!(["ticket-edit", scope, version, "title"]),
            Value::Null,
        )
    };
    assert!(edit("3").is_null());
    assert_eq!(
        serde_json::from_str::<Value>(edit("2").as_str().unwrap()).unwrap()["value"],
        "B"
    );
    let target = format!("note:{}", json!(["p", "t", null, null, null]));
    let note = json!(["composer", target, "1", "body"]);
    assert_eq!(
        read(&state, note.clone(), json!(["strip-note:task:abc", "body"])),
        " Note "
    );
    assert_eq!(read(&state, note, Value::Null), " Note ");
    let answer = json!(["p", "req", "1", "f"]);
    assert!(read(&state, answer.clone(), json!(["request:other", "f"])).is_null());
    assert_eq!(read(&state, answer, json!(["request:xyz", "f"])), "Answer");
    assert_eq!(
        read(
            &state,
            json!(["note:p", "req", "1", "note"]),
            json!(["request:xyz", null])
        ),
        "Why"
    );
    assert_eq!(
        state.load::<String>("swift-original").unwrap().unwrap(),
        STANDARD.encode(record.to_string())
    );
}
