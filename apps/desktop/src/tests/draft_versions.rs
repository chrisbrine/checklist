use super::storage::{ORIGIN, create, profile};
use crate::{drafts::draft, state::State};
use checklist_desktop_core::BridgeReply;
use serde_json::{Value, json};
use uuid::Uuid;

fn edit(state: &State, view: Uuid, patch: Value) -> serde_json::Map<String, Value> {
    let mut request = patch;
    request["key"] = json!(r#"["p","request","2","answer"]"#);
    let mut reply = BridgeReply::success(view, 1, Default::default());
    draft(state, &request.to_string(), &mut reply).unwrap();
    reply.data
}

#[test]
fn stale_save_backspace_and_confirmation_keep_both_versions_after_reopen() {
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    edit(&state, a, json!({"text":"imported","draftVersion":"0"}));
    let observed = edit(&state, b, json!({"text":null}));
    edit(&state, a, json!({"text":"winner","draftVersion":"1"}));
    for (text, clear) in [("local", false), ("", false), ("winner", true)] {
        let reply = edit(
            &state,
            b,
            json!({"text":text,"clear":clear,"draftVersion":observed["draftVersion"]}),
        );
        assert_eq!(reply["conflict"], true);
        assert_eq!(reply["text"], "winner");
        assert_eq!(reply["alternatives"][b.to_string()], "local");
    }
    #[cfg(not(target_os = "macos"))]
    let state = {
        drop(state);
        create(dir, ORIGIN).0
    };
    let current = edit(&state, a, json!({"text":null}));
    assert_eq!(current["alternatives"][b.to_string()], "local");
    let resolution = edit(
        &state,
        a,
        json!({"draftVersion":"2","resolve":current["generation"],"text":"merged"}),
    );
    assert_eq!(resolution["alternatives"], json!({}));
    assert_eq!(resolution["text"], "merged");
}

#[test]
fn tombstone_rejects_aba_and_conflict_resolution_checks_alternative_generation() {
    let (state, _) = create(profile(), ORIGIN);
    let view = Uuid::new_v4();
    for (n, text) in ["same", "", "same"].iter().enumerate() {
        edit(
            &state,
            view,
            json!({"text":text,"draftVersion":n.to_string()}),
        );
    }
    let stale = edit(
        &state,
        view,
        json!({"text":"same","draftVersion":"1","clear":true}),
    );
    assert_eq!(stale["conflict"], true);
    let b = Uuid::new_v4();
    edit(&state, b, json!({"text":"second","draftVersion":"0"}));
    let attempt = edit(
        &state,
        view,
        json!({"text":"mine","draftVersion":"3","resolve":stale["generation"]}),
    );
    assert_eq!(attempt["text"], "same");
    assert_eq!(attempt["alternatives"][b.to_string()], "second");
    assert_eq!(attempt["conflict"], true);
}

#[test]
fn stale_choice_from_same_view_leaves_newer_alternative_and_saved_bytes_untouched() {
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    edit(&state, a, json!({"text":"A","draftVersion":"0"}));
    let displayed = edit(&state, b, json!({"text":"B1","draftVersion":"0"}));
    let latest = edit(&state, b, json!({"text":"B2","draftVersion":"0"}));
    let bytes = dir.read("drafts").unwrap().unwrap();

    for (version, generation) in [
        ("1", &displayed["generation"]),
        ("0", &latest["generation"]),
    ] {
        let rejected = edit(
            &state,
            b,
            json!({"text":"B1","draftVersion":version,"resolve":generation}),
        );
        assert_eq!(rejected, latest);
        assert_eq!(dir.read("drafts").unwrap().unwrap(), bytes);
    }
    #[cfg(not(target_os = "macos"))]
    let state = {
        drop(state);
        create(dir, ORIGIN).0
    };
    let reopened = edit(&state, Uuid::new_v4(), json!({"text":null}));
    assert_eq!(reopened["text"], "A");
    assert_eq!(reopened["alternatives"][b.to_string()], "B2");
    assert_eq!(reopened["generation"], latest["generation"]);
}
