use super::storage::{ORIGIN, create, profile};
use crate::journal::legacy_mac::migrate;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use uuid::Uuid;

fn journal(id: Uuid) -> Value {
    let args = json!({"title":"Unsent","epic_id":"epic"});
    let capture = json!({"title":"Draft","project":"p","brief":"Notes","epic":"epic","pending":false,"identity":Uuid::new_v4()});
    json!({"commands":[{"admission":{"command_id":id,"command_admission":"fixture"},
        "intent":{"method":"task_create","target":{"projectID":"p","form":"capture:abc"},
        "arguments":STANDARD.encode(args.to_string()),"pathArgumentNames":[],"idInBody":false}}],
        "drafts":[{"target":{"form":"ticket-capture"},"content":STANDARD.encode(capture.to_string())}]})
}

#[test]
fn swift_pending_and_draft_survive_restart_without_a_second_import() {
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    let id = Uuid::new_v4();
    let bytes = journal(id).to_string().into_bytes();
    migrate(&state, || Ok(bytes.clone())).unwrap();
    let saved = state.load::<Value>("commands").unwrap().unwrap();
    assert_eq!(saved[id.to_string()]["intent"]["args"]["title"], "Unsent");
    assert_eq!(saved[id.to_string()]["command"], id.to_string());
    assert!(saved[id.to_string()]["receipt"].is_null());
    let drafts = state.load::<Value>("drafts").unwrap().unwrap();
    assert!(
        drafts
            .as_object()
            .unwrap()
            .values()
            .any(|v| v.as_str().unwrap().contains("Draft"))
    );
    assert_eq!(
        state.load::<String>("swift-original").unwrap().unwrap(),
        STANDARD.encode(&bytes)
    );
    migrate(&state, || panic!("must not read again")).unwrap();
}

#[test]
fn malformed_entry_refuses_whole_import_and_can_retry() {
    for field in ["admission", "arguments", "content", "duplicate"] {
        let (state, _) = create(profile(), ORIGIN);
        let mut data = journal(Uuid::new_v4());
        let mut bad = data["commands"][0].clone();
        if field != "duplicate" {
            bad["admission"]["command_id"] = json!(Uuid::new_v4());
        }
        match field {
            "admission" => bad["admission"]["command_admission"] = json!("new\nline"),
            "arguments" => bad["intent"]["arguments"] = json!("!!!"),
            "content" => data["drafts"][0]["content"] = json!("!!!"),
            _ => {}
        }
        data["commands"].as_array_mut().unwrap().push(bad);
        assert!(migrate(&state, || Ok(serde_json::to_vec(&data)?)).is_err());
        for name in ["commands", "drafts", "swift-journal-v1"] {
            assert!(state.load::<Value>(name).unwrap().is_none());
        }
        migrate(&state, || Ok(Vec::new())).unwrap();
    }
}

#[test]
fn empty_and_settled_journals_do_not_create_pending_commands() {
    let mut settled = journal(Uuid::new_v4());
    settled["commands"][0]["settled"] = json!(true);
    for bytes in [
        vec![],
        br#"{"drafts":[],"commands":[]}"#.to_vec(),
        settled.to_string().into_bytes(),
    ] {
        let (state, _) = create(profile(), ORIGIN);
        migrate(&state, || Ok(bytes)).unwrap();
        assert!(
            state
                .load::<Value>("commands")
                .unwrap()
                .is_none_or(|v| v == json!({}))
        );
        migrate(&state, || panic!("already imported")).unwrap();
    }
}

#[test]
fn incomplete_capture_parts_preserve_the_previous_complete_draft() {
    use checklist_desktop_core::BridgeReply;
    let (state, _) = create(profile(), ORIGIN);
    let mut parts = crate::drafts::Buffer::default();
    let mut send = |index, text, last| {
        let part = json!({"draftVersion":if text == "saved" {"0"} else {"1"},"index":index,"text":text,"last":last,"clear":false});
        let mut reply = BridgeReply::success(Uuid::new_v4(), 1, Default::default());
        parts.push(&state, &part.to_string(), &mut reply)
    };
    let read = || {
        state.load::<Value>("drafts").unwrap().unwrap()[r#"["capture","floating","1","form"]"#]["text"]
            .clone()
    };
    send(0, "saved", true).unwrap();
    send(0, "partial", false).unwrap();
    assert!(send(2, "gap", true).is_err());
    assert_eq!(read(), "saved");
    send(0, "new", false).unwrap();
    send(1, " 📘", true).unwrap();
    assert_eq!(read(), "new 📘");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn last_closed_route_and_migration_marker_reopen_with_the_same_profile() {
    let dir = profile();
    let route = json!({"project":"a","tab":"epics"});
    let (state, _) = create(dir.clone(), ORIGIN);
    migrate(&state, || {
        Ok(journal(Uuid::new_v4()).to_string().into_bytes())
    })
    .unwrap();
    state.store("last-workspace", &route).unwrap();
    drop(state);
    let (reopened, _) = create(dir, ORIGIN);
    assert_eq!(
        reopened.load::<Value>("last-workspace").unwrap().unwrap(),
        route
    );
    migrate(&reopened, || panic!("must not import twice")).unwrap();
    assert!(reopened.load::<Value>("commands").unwrap().is_some());
}

#[test]
fn typed_upload_retains_method_path_and_rejects_substitution() {
    let id = Uuid::new_v4();
    let mut data = journal(id);
    let intent = &mut data["commands"][0]["intent"];
    intent["route"] = json!(["v1", "projects", "p", "uploads"]);
    intent["method"] = json!("upload_reserve");
    intent["arguments"] = json!(STANDARD.encode(r#"{"project_id":"p","kind":"attachment"}"#));
    intent["projectIDInBody"] = json!(true);
    let (state, _) = create(profile(), ORIGIN);
    let mut wrong = data.clone();
    wrong["commands"][0]["intent"]["route"][2] = json!("other");
    assert!(migrate(&state, || Ok(serde_json::to_vec(&wrong)?)).is_err());
    wrong["commands"][0]["intent"]["route"][2] = json!("p");
    wrong["commands"][0]["intent"]["method"] = json!("task_create");
    assert!(migrate(&state, || Ok(serde_json::to_vec(&wrong)?)).is_err());
    migrate(&state, || Ok(serde_json::to_vec(&data)?)).unwrap();
    let saved = state.load::<Value>("commands").unwrap().unwrap();
    let action = &saved[id.to_string()]["intent"];
    assert_eq!(action["route"], "/v1/projects/p1_70/uploads");
    assert_eq!(action["args"], json!({"kind":"attachment"}));
}

#[test]
fn invalid_capture_is_retryable_and_existing_floating_draft_wins() {
    let (state, _) = create(profile(), ORIGIN);
    let key = json!(["capture", "floating", "1", "form"]).to_string();
    let original = json!({key.clone(): "newer"});
    state.store("drafts", &original).unwrap();
    let valid = journal(Uuid::new_v4());
    let mut data = valid.clone();
    let raw = STANDARD
        .decode(data["drafts"][0]["content"].as_str().unwrap())
        .unwrap();
    let mut capture: Value = serde_json::from_slice(&raw).unwrap();
    capture["identity"] = json!("malformed");
    data["drafts"][0]["content"] = json!(STANDARD.encode(capture.to_string()));
    assert!(migrate(&state, || Ok(serde_json::to_vec(&data)?)).is_err());
    assert_eq!(state.load::<Value>("drafts").unwrap(), Some(original));
    assert!(state.load::<Value>("commands").unwrap().is_none());
    migrate(&state, || Ok(serde_json::to_vec(&valid)?)).unwrap();
    let stored = state.load::<Value>("drafts").unwrap().unwrap();
    assert_eq!(stored[key], "newer");
    assert_eq!(stored.as_object().unwrap().len(), 2);
}
