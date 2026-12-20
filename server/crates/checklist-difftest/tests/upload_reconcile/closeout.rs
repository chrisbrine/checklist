//! Closeout lists only uploads that can still change and names their real route (CL-784).

use crate::fixture::Env;
use crate::identity_fixture::PROJECT;
use checklist_object_operations::{uploads::Upload, versions::Kind};
use checklist_store_projects::closeout;
use serde_json::Value;

const EXPIRE: &str =
    "UPDATE checklist.uploads SET expires_at=clock_timestamp()-interval '1 minute' WHERE id=$1";

async fn load(env: &Env, ticket: &str) -> Value {
    let mut db = env.pool().acquire().await.unwrap();
    closeout::load(&mut db, PROJECT, ticket, "done", None)
        .await
        .unwrap()
}

fn receipts(closeout: &Value) -> Vec<(String, String)> {
    let items = closeout["outstanding_evidence_receipts"]
        .as_array()
        .unwrap();
    let field = |item: &Value, name: &str| item[name].as_str().unwrap_or_default().to_owned();
    items
        .iter()
        .map(|item| (field(item, "id"), field(item, "resolution")))
        .collect()
}

fn routes(closeout: &Value) -> Vec<Value> {
    let actions = closeout["supported_actions"].as_array().unwrap();
    actions
        .iter()
        .filter(|action| action["action"] == "settle_upload_receipts")
        .cloned()
        .collect()
}

/// Before settlement: both unsettled uploads, one upload route and no attachment route.
fn lists_before(before: &Value, ticket: &str, interrupted: &Upload, reserved: &Upload) {
    let mut listed = receipts(before);
    listed.sort();
    let mut expected = vec![
        (
            interrupted.upload_id.to_string(),
            "service_reconciliation".to_owned(),
        ),
        (reserved.upload_id.to_string(), "issuer_commit".to_owned()),
    ];
    expected.sort();
    assert_eq!(listed, expected, "{before}");
    let route = routes(before);
    assert_eq!(route.len(), 1, "{before}");
    let target = (
        route[0]["tool"].as_str(),
        route[0]["arguments"]["task_id"].as_str(),
    );
    assert_eq!(target, (Some("task_context"), Some(ticket)));
    let actions = before["supported_actions"].as_array().unwrap();
    assert!(
        !actions.iter().any(|a| a["tool"] == "attachment_list"),
        "{actions:?}"
    );
}

/// After settlement only the reservation stays listed, until it lapses too.
async fn lists_after_settlement(env: &Env, ticket: &str, reserved: &Upload) {
    assert_eq!(env.reconcile().await, 1);
    let settled = receipts(&load(env, ticket).await);
    assert_eq!(
        settled,
        vec![(reserved.upload_id.to_string(), "issuer_commit".into())]
    );
    env.execute(EXPIRE, reserved.upload_id).await;
    let closed = load(env, ticket).await;
    assert!(
        receipts(&closed).is_empty() && routes(&closed).is_empty(),
        "{closed}"
    );
}

pub(crate) async fn closeout_lists_unsettled_uploads_with_their_route() {
    let env = Env::new().await;
    let ticket = env.ticket().await;
    let interrupted = env
        .staged(&ticket, Kind::Attachment, b"interrupted commit")
        .await;
    env.claim(&interrupted).await;
    env.interrupted(&interrupted, "attachment_add", "11 minutes")
        .await;
    let reserved = env
        .staged(&ticket, Kind::Attachment, b"reserved, not committed")
        .await;
    let lapsed = env
        .staged(&ticket, Kind::Attachment, b"reservation lapsed")
        .await;
    env.execute(EXPIRE, lapsed.upload_id).await;

    lists_before(&load(&env, &ticket).await, &ticket, &interrupted, &reserved);

    lists_after_settlement(&env, &ticket, &reserved).await;
}
