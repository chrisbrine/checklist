//! CL-608: `group_membership` returns the ticket revision that its membership change advances.
use super::scenarios::{Case, denied, id};
use serde_json::{Value, json};

async fn membership_reply(case: &Case, args: &Value) -> Value {
    let mut db = case.fixture.pool.begin().await.unwrap();
    let reply = case
        .triage_command(&mut db, 0, "group_membership", args)
        .await;
    db.commit().await.unwrap();
    reply
}

async fn revision(case: &Case, task: &Value) -> i64 {
    case.ticket(id(task)).await["revision"].as_i64().unwrap()
}

async fn orchestrated(case: &Case, name: &str) -> (Value, Value) {
    let triage = case
        .orchestrate(0, json!({"action":"start","name":name}))
        .await;
    let revision = case.triage_revision(&triage).await;
    (triage, revision.into())
}

/// The dispatch pattern: an orchestrator adds a ticket to its Triage, then claims it.
pub(crate) async fn claim_with_the_add_reply_revision() {
    let case = Case::new().await;
    let (triage, triage_revision) = orchestrated(&case, "Add then claim").await;
    let task = case.task("Added then claimed").await;
    let read = revision(&case, &task).await;
    let add = json!({"group_id":id(&triage),"expected_revision":triage_revision,
        "task_id":id(&task),"expected_task_revision":read,"action":"add"});
    let added = membership_reply(&case, &add).await;
    let expected = json!([{"task_id":id(&task),"revision":read + 1}]);
    assert_eq!(added["task_revisions"], expected, "the add advances it");
    check_claim(&case, &task, read, &added["task_revisions"][0]["revision"]).await;
    let triage_id = Some(id(&triage));
    assert_eq!(case.membership_id(&task).await.as_deref(), triage_id);
}

async fn check_claim(case: &Case, task: &Value, read: i64, returned: &Value) {
    let stale = json!({"task_id":id(task),"expected_revision":read});
    let refused = denied(case.command(0, "work_claim", stale).await);
    assert_eq!(refused, "REVISION_CONFLICT");
    let claim = json!({"task_id":id(task),"expected_revision":returned});
    let claimed = case.command(0, "work_claim", claim).await.unwrap();
    assert_eq!(claimed["state"], "active");
}

/// Every named ticket is reported in call order, for `changes` and for a removal.
pub(crate) async fn reply_reports_each_named_ticket() {
    let case = Case::new().await;
    let (triage, triage_revision) = orchestrated(&case, "Named revisions").await;
    let first = case.task("First named").await;
    let second = case.task("Second named").await;
    let changes = json!({"triage_id":id(&triage),"expected_revision":triage_revision,
        "changes":[{"task_id":id(&second),"expected_task_revision":1,"action":"add"},
            {"task_id":id(&first),"expected_task_revision":1,"action":"add"}]});
    let added = membership_reply(&case, &changes).await;
    let rows = json!([{"task_id":id(&second),"revision":2},{"task_id":id(&first),"revision":2}]);
    assert_eq!(added["task_revisions"], rows);
    check_removal(&case, &triage, &first).await;
    assert_eq!(revision(&case, &second).await, 2);
}

async fn check_removal(case: &Case, triage: &Value, task: &Value) {
    let remove = json!({"group_id":id(triage),"expected_revision":case.triage_revision(triage).await,
        "task_id":id(task),"expected_task_revision":2,"action":"remove"});
    let removed = membership_reply(case, &remove).await;
    let rows = json!([{"task_id":id(task),"revision":3}]);
    assert_eq!(removed["task_revisions"], rows);
    assert_eq!(case.membership_id(task).await, None);
}
