//! The reply mark after a call that changes the tools that a channel lists.

use super::*;

pub(super) fn marked(reply: &Value) -> bool {
    reply.get(catalog::CATALOG_CHANGED) == Some(&Value::Bool(true))
}

#[tokio::test]
async fn a_first_enrollment_on_a_channel_that_never_listed_is_marked() {
    let mut host = Fake::default();
    let replies = drive(&mut host, vec![request(1, "tools/call", Some(A))]).await;
    assert_eq!(replies[0]["result"]["conversation"], A);
    assert!(marked(&replies[0]));
}

#[tokio::test]
async fn an_enrollment_marks_a_shrinking_list_and_not_an_unchanged_one() {
    let shared = [json!({"name":"task_create"}), json!({"name":"ticket_get"})];
    for (extra, expected) in [(Some(json!({"name":"ticket_list"})), true), (None, false)] {
        let mut host = Fake {
            stored: shared.iter().cloned().chain(extra).collect(),
            ..Fake::default()
        };
        let replies = list_around_enrollment(&mut host).await;
        assert_eq!(marked(&replies[1]), expected);
        assert_eq!(
            names(&replies[2]),
            ["service_info", "task_create", "ticket_get"]
        );
    }
}

#[tokio::test]
async fn an_error_reply_that_still_enrolled_is_marked() {
    let mut host = Fake {
        ro: true,
        stored: vec![json!({"name":"task_list","annotations":{"readOnlyHint":true}})],
        ..Fake::default()
    };
    let mut call = request(2, "tools/call", Some(A));
    call["params"]["name"] = json!("task_create");
    let replies = drive(&mut host, vec![request(1, "tools/list", None), call]).await;
    assert_eq!(names(&replies[0]), ["service_info", "task_list"]);
    assert!(replies[1].to_string().contains("READ_ONLY_CLI_CHANNEL"));
    assert!(marked(&replies[1]));
    assert_eq!(host.enrolls.len(), 1);
}

#[tokio::test]
async fn a_revoked_enrollment_that_restores_the_listed_tools_is_not_marked() {
    let mut host = Fake {
        revoke_exchange: true,
        ..Fake::default()
    };
    let replies = list_around_enrollment(&mut host).await;
    assert!(!marked(&replies[1]));
    assert_eq!(host.revoked.len(), 1);
    assert_eq!(names(&replies[2]), ["service_info"]);
}
