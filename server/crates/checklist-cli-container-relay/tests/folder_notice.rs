//! CL-1027: what an agent reads when its folder has no usable binding, through the public
//! `broker::serve`.

pub mod support;

use checklist_cli_container_relay::{EnrollRefusal, FolderNotice, Tools, workspace_bind};
use checklist_client::commands::{FolderState, mcp::channel::stamp_deadline};
use serde_json::{Value, json};
use std::time::Duration;
use support::{TestHost, run_exchange};
use tokio::time::Instant;
use uuid::Uuid;

const PATH: &str = "/workspaces/project";
const CONVERSATION: Uuid = Uuid::from_u128(0x4000_8000_0000_0000_1027);

/// A host whose conversations enroll at home, in a folder with this state.
fn home(state: FolderState) -> TestHost {
    TestHost {
        catalog: Tools {
            folder: FolderNotice::new(PATH, state),
            ..Tools::default()
        },
        ..TestHost::default()
    }
}

async fn call(host: &mut TestHost, tools: &[&str]) -> Vec<Value> {
    let request = |(id, tool): (usize, &&str)| {
        let mut frame = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":{},"_meta":{"conversation":CONVERSATION}}});
        stamp_deadline(&mut frame, Instant::now() + Duration::from_secs(30)).unwrap();
        frame
    };
    run_exchange(host, tools.iter().enumerate().map(request).collect()).await
}

fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap()
}

/// The fault as it was: a failed enrollment always reads "Send it again". That stays right
/// for a failure that another try can repair.
#[tokio::test]
async fn an_enrollment_that_can_recover_still_says_send_it_again() {
    let mut host = TestHost {
        refusal: Some(|| EnrollRefusal::other("agent_enrollment: Checklist returned HTTP 503")),
        ..TestHost::default()
    };
    let replies = call(&mut host, &["task_list"]).await;
    assert_eq!(
        replies[0]["result"]["structuredContent"]["error"]["code"],
        "CHECKLIST_UNAVAILABLE"
    );
    assert!(
        text(&replies[0]).ends_with("Send it again."),
        "{}",
        text(&replies[0])
    );
    assert!(
        !text(&replies[0]).contains("agent_enrollment"),
        "the reason stays in the journal"
    );
}

#[tokio::test]
async fn a_conversation_that_lost_its_folder_binding_reads_what_to_do() {
    let mut host = TestHost {
        refusal: Some(|| {
            EnrollRefusal::stopped(FolderNotice::new(PATH, FolderState::NotRecognised))
        }),
        ..TestHost::default()
    };
    for reply in call(&mut host, &["task_list", "work_claim"]).await {
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "FOLDER_BINDING_LOST");
        assert_eq!(
            error["details"]["folder_binding"]["state"],
            "not_recognised"
        );
        let mut words = [
            PATH,
            "Start a new conversation",
            "project_workspace_bind",
            "work_takeover",
        ]
        .iter();
        assert!(
            words.all(|words| text(&reply).contains(words)),
            "{}",
            text(&reply)
        );
        assert!(!text(&reply).contains("Send it again"), "{}", text(&reply));
    }
}

#[tokio::test]
async fn the_first_answers_explain_an_unbound_folder_until_it_is_bound() {
    let mut host = home(FolderState::NotBound);
    let tools = [
        "project_resolve",
        "service_info",
        "work_claim",
        "work_submit_prepare",
        "task_list",
        workspace_bind::TOOL,
        "project_resolve",
    ];
    let replies = call(&mut host, &tools).await;
    let state = |index: usize| {
        replies[index]["result"]["structuredContent"]["folder_binding"]["state"].clone()
    };
    for index in 0..4 {
        assert_eq!(state(index), "not_bound", "{}", tools[index]);
        assert!(
            text(&replies[index]).contains("project_workspace_bind"),
            "{}",
            tools[index]
        );
    }
    assert_eq!((state(4), state(5)), (Value::Null, Value::Null));
    assert_eq!(
        state(6),
        "bound_for_new_conversations",
        "after the bind on this channel"
    );
    assert!(!text(&replies[6]).contains("project_workspace_bind"));
}

#[tokio::test]
async fn a_refused_hand_in_names_the_missing_binding() {
    let mut host = home(FolderState::NotBound);
    host.refuse_calls = true;
    let replies = call(
        &mut host,
        &[
            "work_submit_prepare",
            "work_submit",
            workspace_bind::TOOL,
            "work_submit",
        ],
    )
    .await;
    for index in [0, 1, 3] {
        let error = &replies[index]["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "INVALID_INPUT");
        assert_eq!(
            error["details"]["folder_binding"]["state"], "not_bound",
            "a refused bind changes nothing"
        );
        assert!(
            text(&replies[index]).contains("no work_source_capture"),
            "{}",
            text(&replies[index])
        );
    }
}

#[tokio::test]
async fn a_conversation_with_its_folder_binding_reads_nothing_new() {
    let mut host = home(FolderState::Bound);
    let replies = call(&mut host, &["project_resolve"]).await;
    assert!(
        replies[0]["result"]["structuredContent"]
            .get("folder_binding")
            .is_none()
    );
}
