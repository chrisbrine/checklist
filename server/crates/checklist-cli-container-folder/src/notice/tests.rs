use super::*;

const PATH: &str = "/workspaces/project";
const STATES: [FolderState; 8] = [
    FolderState::BoundForNewConversations,
    FolderState::NotBound,
    FolderState::NotRecognised,
    FolderState::Ambiguous,
    FolderState::BindingEnded,
    FolderState::ProjectClosed,
    FolderState::Revoked,
    FolderState::ConversationEnded,
];

fn notice(state: FolderState) -> FolderNotice {
    FolderNotice::new(PATH, state).unwrap()
}

fn answer(data: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"isError":false,
        "content":[{"type":"text","text":data.to_string()}],"structuredContent":data}})
}

#[test]
fn a_bound_folder_says_nothing() {
    assert!(FolderNotice::new(PATH, FolderState::Bound).is_none());
}

#[test]
fn the_first_answers_name_the_folder_and_the_two_steps() {
    for tool in FIRST_ANSWERS {
        let mut reply = answer(&json!({"state":"ambiguous"}));
        notice(FolderState::NotBound).attach(tool, &mut reply);
        let block = &reply["result"]["structuredContent"][BLOCK];
        assert_eq!(
            (&block["state"], &block["path"]),
            (&json!("not_bound"), &json!(PATH))
        );
        let message = block["message"].as_str().unwrap();
        for words in [
            "not bound to a project now",
            "project_workspace_bind",
            "Start a new conversation",
        ] {
            assert!(message.contains(words), "{message}");
        }
        assert_eq!(block["next_steps"].as_array().unwrap().len(), 2);
        // The text that a model reads carries the same words.
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("project_workspace_bind"), "{text}");
    }
    let mut other = answer(&json!({"tasks":[]}));
    notice(FolderState::NotBound).attach("task_list", &mut other);
    assert_eq!(other, answer(&json!({"tasks":[]})));
}

#[test]
fn a_refusal_that_the_missing_binding_explains_says_so() {
    let refusal = || {
        tool_error_details(
            json!(1),
            "INVALID_INPUT",
            "INVALID_INPUT: Invalid fields.",
            json!({"field":"evidence_manifest.source_capture.capture_id"}),
            None,
        )
    };
    for tool in EFFECTS {
        let mut reply = refusal();
        notice(FolderState::NotRecognised).attach(tool, &mut reply);
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "INVALID_INPUT");
        assert_eq!(
            error["details"]["field"],
            "evidence_manifest.source_capture.capture_id"
        );
        assert_eq!(error["details"][BLOCK]["state"], "not_recognised");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("INVALID_INPUT: Invalid fields. The folder /workspaces/project"),
            "{text}"
        );
        assert!(text.contains("no work_source_capture") && text.contains("project_workspace_bind"));
    }
    let mut other = refusal();
    notice(FolderState::NotRecognised).attach("task_edit", &mut other);
    assert_eq!(other, refusal());
}

#[test]
fn an_unrelated_refusal_keeps_its_own_words() {
    let refusal = |code: &str, details: Value| {
        tool_error_details(json!(1), code, &format!("{code}: no."), details, None)
    };
    for (code, details) in [
        ("REVISION_CONFLICT", json!({"revision":4})),
        ("CLAIM_CONFLICT", json!({})),
        ("DEPENDENCY_UNSATISFIED", json!({})),
        ("INVALID_INPUT", json!({"field":"expected_revision"})),
        (
            "INVALID_INPUT",
            json!({"field":"evidence_manifest.decision.text"}),
        ),
        ("INVALID_INPUT", json!({})),
        ("FORBIDDEN", json!({})),
    ] {
        for tool in EFFECTS {
            let mut reply = refusal(code, details.clone());
            notice(FolderState::NotBound).attach(tool, &mut reply);
            assert_eq!(reply, refusal(code, details.clone()), "{tool}");
        }
    }
    for code in ["FILE_ACCESS_REQUIRED", "SOURCE_ATTESTATION_REFUSED"] {
        let mut reply = refusal(code, json!({"reason":"workspace_not_bound"}));
        notice(FolderState::NotBound).attach("work_claim", &mut reply);
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("project_workspace_bind"), "{text}");
    }
}

#[test]
fn a_stopped_conversation_never_reads_send_it_again() {
    for state in STATES {
        let reply = notice(state).stopped(json!(7));
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!((&reply["id"], &error["code"]), (&json!(7), &json!(LOST)));
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("FOLDER_BINDING_LOST: ") && text.contains(PATH),
            "{text}"
        );
        assert!(!text.contains("Send it again"), "{text}");
        assert!(text.contains("work_takeover"), "{text}");
    }
}

#[test]
fn a_folder_that_an_agent_cannot_bind_names_the_owner_and_a_new_folder() {
    for state in STATES {
        let message = notice(state).message();
        let locked = matches!(state, FolderState::ProjectClosed | FolderState::Revoked);
        for words in [
            "Ask the owner",
            "make a new top-level folder at the old path",
        ] {
            assert_eq!(message.contains(words), locked, "{state:?}: {message}");
        }
        assert_eq!(
            message.contains("Call project_workspace_bind in this folder"),
            notice(state).bindable(),
            "{state:?}: {message}"
        );
    }
}

#[test]
fn a_binding_that_only_ended_names_the_same_project() {
    let message = notice(FolderState::BindingEnded).message();
    assert!(message.contains("the ID of the same project"), "{message}");
    assert!(
        !message.contains("archived") && !message.contains("owner"),
        "{message}"
    );
    let revoked = notice(FolderState::Revoked).message();
    assert!(revoked.contains("was revoked"), "{revoked}");
}
