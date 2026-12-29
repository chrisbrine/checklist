use super::*;

const PATH: &str = "/workspaces/project";
const STATES: [FolderState; 7] = [
    FolderState::BoundForNewConversations,
    FolderState::NotBound,
    FolderState::NotRecognised,
    FolderState::Ambiguous,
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
fn only_a_folder_that_an_agent_may_bind_names_the_bind() {
    for state in STATES {
        let bindable = matches!(
            state,
            FolderState::NotBound | FolderState::NotRecognised | FolderState::Ambiguous
        );
        assert_eq!(
            notice(state).message().contains("project_workspace_bind"),
            bindable,
            "{state:?}"
        );
    }
}
