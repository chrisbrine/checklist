//! The reply mark after a call that changes the tools that a channel lists.

use super::*;
use checklist_client::commands::mcp::CATALOG_CHANGED;

pub(super) fn marked(reply: &Value) -> bool {
    reply.get(CATALOG_CHANGED) == Some(&Value::Bool(true))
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
    // The definitions that each enrollment discovers, so the stored list is unchanged.
    let shared = [
        json!({"name":"ticket_get","annotations":{"readOnlyHint":true}}),
        json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
    ];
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
async fn a_revocation_that_shrinks_the_listed_tools_is_marked() {
    let mut host = Fake {
        revoke_at: Some(2),
        ..Fake::default()
    };
    let calls = [1, 2].map(|id| request(id, "tools/call", Some(A)));
    let mut requests = Vec::from(calls);
    requests.push(request(3, "tools/list", None));
    let replies = drive(&mut host, requests).await;
    assert!(marked(&replies[0]));
    assert!(marked(&replies[1]), "the revocation emptied the list");
    assert_eq!(host.revoked.len(), 1);
    assert_eq!(names(&replies[2]), ["service_info"]);
}

/// A cancel that comes after its reply means that the shim dropped the reply, so the
/// next reply is marked: the client may lack the tools of the dropped one.
#[tokio::test]
async fn a_cancel_after_the_reply_marks_the_next_reply() {
    // The stored catalog is the enrolled one, so an enrollment alone changes nothing.
    let mut host = Fake {
        stored: vec![
            json!({"name":"ticket_get","annotations":{"readOnlyHint":true}}),
            json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
        ],
        ..Fake::default()
    };
    for dropped in ["tools/list", "tools/call"] {
        let mut requests = vec![request(1, dropped, Some(A))];
        requests.push(cancel_request(&json!(1)));
        requests.extend([2, 3].map(|id| request(id, "tools/call", Some(A))));
        let replies = drive(&mut host, requests).await;
        assert_eq!(replies.len(), 3);
        assert!(marked(&replies[1]), "after a dropped {dropped}");
        assert!(!marked(&replies[2]), "after a dropped {dropped}");
    }
}

/// The shim drops the reply of a call that the client cancelled, so the change of
/// that call marks the next reply instead, unless a list gave the new tools first.
#[tokio::test]
async fn a_cancelled_enrollment_marks_the_next_reply_instead() {
    for (between, expected) in [("tools/call", true), ("tools/list", false)] {
        let mut host = Fake {
            cancel_at: Some(1),
            ..Fake::default()
        };
        let mut requests = vec![request(1, "tools/call", Some(A))];
        requests.push(request(2, between, Some(A)));
        requests.push(request(3, "tools/call", Some(A)));
        let replies = drive(&mut host, requests).await;
        assert_eq!(replies[0]["error"]["code"], REQUEST_CANCELLED);
        assert!(!marked(&replies[0]));
        assert_eq!(marked(&replies[1]), expected, "after {between}");
        assert!(!marked(&replies[2]), "after {between}");
    }
}

/// At the channel limit the broker releases the conversations that no rollout holds.
/// When the enrollment that needed the room then fails, the list still shrank.
#[tokio::test]
async fn an_eviction_before_a_failed_enrollment_marks_the_shrunk_list() {
    let mut host = Fake {
        fail_after: Some(CONVERSATION_LIMIT),
        inventories: RefCell::new(VecDeque::from([BTreeSet::new()])),
        ..Fake::default()
    };
    let requests = (0..=CONVERSATION_LIMIT)
        .map(|n| {
            let conversation = Uuid::from_u128(n as u128 + 1).to_string();
            request(n as u64, "tools/call", Some(&conversation))
        })
        .collect();
    let replies = drive(&mut host, requests).await;
    assert_eq!(replies.len(), CONVERSATION_LIMIT + 1);
    assert!(marked(&replies[0]));
    assert!(
        replies[1..CONVERSATION_LIMIT]
            .iter()
            .all(|reply| !marked(reply))
    );
    assert!(marked(&replies[CONVERSATION_LIMIT]));
    assert_eq!(host.enrolls.len(), CONVERSATION_LIMIT + 1);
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

#[tokio::test]
async fn the_stored_catalog_lists_before_the_first_enrollment_only() {
    let mut host = Fake {
        stored: vec![
            json!({"name":"ticket_list"}),
            json!({"name":"service_info"}),
        ],
        ..Fake::default()
    };
    let replies = list_around_enrollment(&mut host).await;
    assert_eq!(names(&replies[0]), ["service_info", "ticket_list"]);
    assert_eq!(
        names(&replies[2]),
        ["service_info", "task_create", "ticket_get"]
    );
    assert!(host.enrolls.len() == 1 && host.exchanges == 1);
}

/// CL-687: a later enrollment whose `project_workspace_bind` call is cancelled
/// mid-request holds the catalog change until the next delivered reply or `tools/list`.
#[tokio::test]
async fn a_cancelled_workspace_bind_on_a_later_enrollment_marks_the_next_reply() {
    let first = vec![json!({"name":"ticket_get","annotations":{"readOnlyHint":true}})];
    let second = vec![
        first[0].clone(),
        json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
    ];
    for (between, expected) in [("tools/call", true), ("tools/list", false)] {
        let mut host = Fake {
            discovered: vec![first.clone(), second.clone()],
            cancel_at: Some(2),
            ..Fake::default()
        };
        let mut bind = request(3, "tools/call", Some(B));
        bind["params"]["name"] = json!(crate::workspace_bind::TOOL);
        let reqs = vec![
            request(1, "tools/list", None),
            request(2, "tools/call", Some(A)),
            bind,
            request(4, between, Some(A)),
            request(5, "tools/call", Some(A)),
        ];
        let replies = drive(&mut host, reqs).await;
        assert!(marked(&replies[1]));
        assert_eq!(replies[2]["error"]["code"], REQUEST_CANCELLED);
        assert!(!marked(&replies[2]));
        assert_eq!(marked(&replies[3]), expected, "after {between}");
        assert!(!marked(&replies[4]), "after {between}");
    }
}
