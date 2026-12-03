#[path = "mod.rs"]
pub mod assembly;
#[path = "../identity_support/core.rs"]
pub mod identity_fixture;

use assembly::operation_wait::wait_for_terminal_reply;
use futures_util::FutureExt;
use reqwest::StatusCode;
use serde_json::json;
use std::{future::ready, panic::AssertUnwindSafe};

#[tokio::test]
async fn malformed_pending_revision_fails_before_valid_terminal_reply() {
    let mut retried = Vec::new();
    for (case, revision) in [("zero", Some(0)), ("missing", None), ("negative", Some(-1))] {
        let mut pending = json!({
            "command_id": "command",
            "operation_id": "operation",
            "command_outcome": "accepted",
            "data": {"id": "operation", "state": "queued"},
            "wait": {"finished": false},
        });
        if let Some(revision) = revision {
            pending["data"]["revision"] = json!(revision);
        }
        let terminal = json!({
            "command_id": "command",
            "operation_id": "operation",
            "command_outcome": "succeeded",
            "data": {"id": "result", "revision": 2},
            "wait": {"finished": true},
        });
        let mut replies = [pending, terminal].into_iter();
        let result = AssertUnwindSafe(wait_for_terminal_reply("command", "operation", || {
            ready((StatusCode::OK, replies.next().unwrap()))
        }))
        .catch_unwind()
        .await;

        match result {
            Ok(_) => retried.push(case),
            Err(failure) => {
                assert_eq!(
                    failure.downcast_ref::<String>().map(String::as_str),
                    Some("/v1/operations/{operation_id}/wait: no error code"),
                    "{case}"
                );
                assert_eq!(replies.len(), 1, "{case}: consumed the terminal reply");
            }
        }
    }
    assert!(retried.is_empty(), "retried invalid revisions: {retried:?}");
}
