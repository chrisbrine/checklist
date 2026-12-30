pub(crate) use checklist_difftest_support::identity as fixtures;

use checklist_domain::identity::Permission;
use fixtures::{Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding};
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn native_proof_level_l2_owner_roster_and_session_list_show_isolated() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let mut binding = native_binding();
    binding.binding_scope = "codex_cli".into();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = binding.binding_scope.clone();
    let key = Key::new();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let worker = f.agent(&key, &machine, &binding).await;
    let sessions = f
        .service
        .session_list(
            &f.owner.access_token,
            PROJECT,
            &json!({}),
            &checklist_store_activity_service::activity::CursorKey::new(1, [1; 32]),
        )
        .await
        .unwrap();
    let session = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == worker.issuer_id)
        .unwrap();
    assert_eq!(session["proof_level"], "isolated");
    let owner_item: Value = sqlx::query_scalar(
        "SELECT item FROM checklist.agents_roster_sessions WHERE project_id=$1 AND session_id=$2",
    )
    .bind(PROJECT)
    .bind(worker.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(owner_item["proof_level"], "isolated");
    assert!(
        owner_item["label"]
            .as_str()
            .unwrap()
            .ends_with(" · Isolated proof")
    );
}

#[checklist_test_pg::pg_test]
async fn session_list_pages_a_project_with_more_sessions_than_one_page() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = "codex_cli".into();
    let key = Key::new();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let mut workers = Vec::new();
    for conversation in ["conversation-1", "conversation-2", "conversation-3"] {
        let mut binding = native_binding();
        binding.binding_scope = "codex_cli".into();
        binding.conversation = conversation.into();
        workers.push(f.agent(&key, &machine, &binding).await.issuer_id);
    }
    let first = list(&f, json!({"limit":2})).await.unwrap();
    assert_eq!(first["sessions"].as_array().unwrap().len(), 2);
    let token = first["next_cursor"]
        .as_str()
        .expect("a full page has a cursor");
    let second = list(&f, json!({"limit":2,"cursor":token})).await.unwrap();
    assert!(second.get("next_cursor").is_none());
    let mut seen: Vec<_> = [&first, &second]
        .iter()
        .flat_map(|page| page["sessions"].as_array().unwrap())
        .map(|session| session["id"].clone())
        .collect();
    seen.sort_by_key(ToString::to_string);
    seen.dedup();
    assert!(
        workers.iter().all(|worker| seen.contains(&json!(worker))),
        "{seen:?}"
    );
    assert!(list(&f, json!({"limit":3,"cursor":token})).await.is_none());
    assert!(list(&f, json!({"limit":201})).await.is_none());
}

async fn list(f: &Fixture, args: Value) -> Option<Value> {
    let key = checklist_store_activity_service::activity::CursorKey::new(1, [1; 32]);
    let service = &f.service;
    service
        .session_list(&f.owner.access_token, PROJECT, &args, &key)
        .await
        .ok()
}
