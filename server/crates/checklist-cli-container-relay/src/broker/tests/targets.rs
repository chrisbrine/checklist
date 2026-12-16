use super::*;
use crate::catalog::tests::{Dir, deep_comparisons};

#[tokio::test]
async fn keeps_root_and_each_subagent_in_separate_broker_entries() {
    let mut host = Fake::default();
    let calls = [
        Some("agent-one"),
        None,
        Some("agent-two"),
        Some("agent-one"),
    ];
    let requests = calls
        .iter()
        .enumerate()
        .map(|(index, subagent)| {
            let mut call = request(index as u64 + 1, "tools/call", Some(A));
            call["params"]["_meta"]["subagent"] = json!(subagent);
            call
        })
        .collect();
    let replies = drive(&mut host, requests).await;
    assert_eq!(host.enrolls.len(), 3);
    assert_eq!(host.exchanges, 4);
    for (reply, subagent) in replies.iter().zip(calls) {
        assert_eq!(reply["result"]["conversation"], A);
        assert_eq!(reply["result"]["subagent"], json!(subagent));
    }
}

#[test]
fn shared_capacity_keeps_children_of_held_conversations() {
    let root = Uuid::new_v4();
    let host = Fake {
        inventories: RefCell::new([BTreeSet::from([root])].into()),
        ..Fake::default()
    };
    let mut entries = (0..CONVERSATION_LIMIT)
        .map(|i| {
            let target = ConversationTarget {
                conversation: if i == 0 { root } else { Uuid::new_v4() },
                subagent: Some(format!("agent-{i}")),
            };
            (
                target.clone(),
                Enrolled {
                    session: target,
                    tools: Tools::default(),
                    discovered: 0,
                },
            )
        })
        .collect();
    assert_eq!(capacity_failure(&host, &mut entries, Instant::now()), None);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.keys().next().unwrap().conversation, root);
}

#[tokio::test]
async fn full_channel_reports_an_enrollment_diagnostic_and_keeps_serving_existing_threads() {
    let mut requests = full_channel_requests();
    requests.push(conversation_call(99, 1));
    let mut host = Fake::default();
    let replies = drive(&mut host, requests).await;

    let refused = &replies[CONVERSATION_LIMIT];
    assert_enrollment_diagnostic(refused);
    assert_eq!(host.enrolls.len(), CONVERSATION_LIMIT);
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 1);
}

#[tokio::test]
async fn full_shared_channel_preserves_live_and_replay_entries_and_allows_resume() {
    let last = CONVERSATION_LIMIT + 1;
    let mut requests = full_channel_requests();
    requests.extend([
        conversation_call(101, last),
        conversation_call(102, last),
        conversation_call(103, 3),
        conversation_call(104, 1),
        conversation_call(105, 2),
    ]);
    let held = |detached: &[usize]| {
        (1..=last)
            .filter(|n| !detached.contains(n))
            .map(|n| Uuid::from_u128(n as u128))
            .collect()
    };
    let mut host = Fake {
        inventories: RefCell::new([held(&[]), held(&[1]), held(&[1, 2]), held(&[3])].into()),
        replay: [Uuid::from_u128(1)].into(),
        ..Fake::default()
    };
    let replies = drive(&mut host, requests).await;
    assert_eq!(replies.len(), last + 5);
    assert_enrollment_diagnostic(&replies[CONVERSATION_LIMIT]);
    assert_enrollment_diagnostic(&replies[last]);
    let resumed = [last, 3, 1, 2].map(|n| Uuid::from_u128(n as u128));
    for (reply, thread) in replies[last + 1..].iter().zip(resumed) {
        assert_eq!(reply["result"]["conversation"], thread.to_string());
    }
    assert_eq!(
        &host.enrolls[CONVERSATION_LIMIT..],
        &[resumed[0], resumed[3]].map(ConversationTarget::root)
    );
    assert!(host.revoked.is_empty());
    assert!(host.inventories.borrow().is_empty());
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 4);
}

fn full_channel_requests() -> Vec<Value> {
    (1..=CONVERSATION_LIMIT + 1)
        .map(|n| conversation_call(n as u64, n))
        .collect()
}

fn conversation_call(id: u64, number: usize) -> Value {
    let thread = Uuid::from_u128(number as u128).to_string();
    request(id, "tools/call", Some(&thread))
}

/// The production path: each enrollment discovers a new `Vec`, which the relay interns
/// once while it stores it (`resume_or_enroll` calls `Catalogs::remember`); the container
/// host adds `workspace_bind`, and the broker keeps that shared copy as it is.
#[tokio::test]
async fn each_enrollment_compares_its_catalog_once_and_the_broker_keeps_the_stored_copy() {
    let dir = Dir::new();
    let ticket_get = format!("ticket_get_{}", Uuid::new_v4());
    let discovered = vec![
        json!({"name": ticket_get, "annotations": {"readOnlyHint": true}}),
        json!({"name": "task_create", "annotations": {"readOnlyHint": false}}),
    ];
    let mut host = Fake {
        discovered: vec![discovered.clone()],
        catalogs: Some(Catalogs::open(&dir.0, dir.uid())),
        host_tools: vec![crate::workspace_bind::schema()],
        ..Fake::default()
    };
    let compared = deep_comparisons();
    let replies = drive(
        &mut host,
        vec![
            conversation_call(1, 1),
            conversation_call(2, 2),
            conversation_call(3, 3),
            request(4, "tools/list", None),
        ],
    )
    .await;
    // The first catalog is new; each later enrollment compares it once, never twice.
    assert_eq!(deep_comparisons() - compared, 2);
    let stored = host.catalogs.as_ref().unwrap().get(WORKSPACE);
    assert_eq!(*stored, discovered);
    assert_eq!(host.handed.len(), 3);
    assert!(host.handed.iter().all(|kept| Arc::ptr_eq(kept, &stored)));
    assert_eq!(
        names(&replies[3]),
        [
            "service_info",
            "project_workspace_bind",
            "task_create",
            &ticket_get
        ]
    );
}
