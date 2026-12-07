#[path = "identity/fixtures.rs"]
pub mod fixtures;

use checklist_domain::identity::Permission;
use fixtures::{Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding};
use serde_json::{Value, json};

#[tokio::test]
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
        .session_list(&f.owner.access_token, PROJECT, &json!({}))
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
