#[path = "../projects/query_counter.rs"]
mod query_counter;

use crate::identity_fixture::PROJECT;
use crate::scenarios::{Case, id};
use checklist_store_runtime::review::batches;
use query_counter::CountedPg;
use serde_json::{Value, json};

async fn create_triage_with_tasks(case: &Case, tasks: &[Value]) -> Value {
    let triage = case.triage("Batch Hydration Triage").await;
    for task in tasks {
        case.membership(&triage, id(task), "add").await;
    }
    triage
}

async fn prepare_batch(case: &Case, triage: &Value, entries: &[Value]) -> Value {
    let rev: i64 = sqlx::query_scalar("SELECT revision::bigint FROM checklist.triages WHERE id=$1")
        .bind(id(triage))
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
    case.command(
        1,
        "batch_prepare",
        json!({"triage_id": id(triage), "expected_revision": rev, "phase": "review", "tasks": entries}),
    )
    .await
    .unwrap()
}

async fn seed_review_cohort(case: &Case) -> (Vec<Value>, Value) {
    let mut ready = Vec::new();
    for i in 0..8 {
        let task = case.task(&format!("Review ready {i}")).await;
        case.submit(&task, 0).await;
        ready.push(task);
    }
    let claimed = case.task("Active implementation").await;
    let _claim = case.claim(&claimed, 0).await;
    let no_request = case.task("No review request").await;
    let stale = case.task("Stale target").await;
    case.submit(&stale, 0).await;
    sqlx::query(
        "UPDATE checklist.tickets SET details = details || '{\"acceptance_revision\":2}'::jsonb
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&stale))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,details)
         SELECT project_id,'extra-queued-req',1,task_id,manifest_id,'security','queued',created_at + interval '1 second','{}'::jsonb
         FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 LIMIT 1",
    )
    .bind(PROJECT)
    .bind(id(&ready[0]))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let human_gate = case.task("Human gate").await;
    case.submit(&human_gate, 0).await;
    sqlx::query(
        "UPDATE checklist.review_requests SET gate='human_approval' WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(id(&human_gate))
    .execute(&case.fixture.pool)
    .await
    .unwrap();

    let mut all = ready.clone();
    all.extend([claimed, no_request, stale, human_gate]);
    let triage = create_triage_with_tasks(case, &all).await;
    (ready, triage)
}

async fn create_lifecycle_batches(case: &Case, triage: &Value, ready: &[Value], entries: &[Value]) {
    let _prepared = prepare_batch(case, triage, &entries[0..2]).await;
    let b_active = prepare_batch(case, triage, &entries[2..4]).await;
    let _ = case
        .command(
            1,
            "batch_claim",
            json!({"batch_id": id(&b_active), "expected_revision": b_active["revision"], "policy_revision": b_active["policy_revision"]}),
        )
        .await
        .unwrap();
    let b_done = prepare_batch(case, triage, &entries[4..6]).await;
    let done_disp = case
        .command(
            2,
            "batch_claim",
            json!({"batch_id": id(&b_done), "expected_revision": b_done["revision"], "policy_revision": b_done["policy_revision"]}),
        )
        .await
        .unwrap();
    let claims = done_disp["claims"].as_array().unwrap();
    let pass_claim = claims
        .iter()
        .find(|c| c["task_id"] == ready[4]["id"])
        .unwrap();
    let fail_claim = claims
        .iter()
        .find(|c| c["task_id"] == ready[5]["id"])
        .unwrap();
    let pass = case.pass_input(pass_claim, 2).await;
    let mut reject = case.pass_input(fail_claim, 2).await;
    reject["verdict"] = json!("reject");
    reject
        .as_object_mut()
        .unwrap()
        .remove("acceptance_assessment");
    case.command(
        2,
        "batch_review_record",
        json!({"batch_id": id(&b_done), "expected_revision": b_done["revision"], "members": [pass, reject]}),
    )
    .await
    .unwrap();
    let b_discarded = prepare_batch(case, triage, &entries[6..8]).await;
    case.command(
        1,
        "batch_discard",
        json!({"batch_id": id(&b_discarded), "expected_revision": b_discarded["revision"], "reason": "No longer needed"}),
    )
    .await
    .unwrap();
}

async fn verify_batch_list(case: &Case, counted: &mut CountedPg) {
    counted.reset();
    let listed = batches::read(
        &mut counted.conn,
        PROJECT,
        "batch_list",
        &json!({}),
        case.subject(1),
    )
    .await
    .unwrap();
    let q_list = counted.queries();
    let items = listed["batches"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["lifecycle"], "prepared");
    assert_eq!(items[1]["lifecycle"], "claimed");
    assert_eq!(items[2]["lifecycle"], "claimed");
    assert_eq!(items[3]["lifecycle"], "discarded");
    assert_eq!(items[2]["outcomes"][0]["state"], "completed");
    assert_eq!(items[2]["outcomes"][1]["state"], "failed");
    assert!(
        q_list <= 5,
        "batch_list should batch batches/tickets/outcomes/meta <= 5 queries, got {q_list}"
    );
    for item in items {
        let single = batches::read(
            &mut counted.conn,
            PROJECT,
            "batch_get",
            &json!({"batch_id": item["id"]}),
            case.subject(1),
        )
        .await
        .unwrap();
        assert_eq!(item, &single);
    }
}

#[checklist_test_pg::pg_test]
async fn review_batch_inputs_and_batch_list_hydration() {
    let case = Case::new().await;
    let (ready, triage) = seed_review_cohort(&case).await;
    let mut counted = CountedPg::connect(&case.fixture.pool).await;
    counted.reset();
    let inputs = batches::read(
        &mut counted.conn,
        PROJECT,
        "review_batch_inputs",
        &json!({"triage_id": id(&triage)}),
        case.subject(1),
    )
    .await
    .unwrap();
    let q_inputs = counted.queries();
    let entries = inputs["tasks"].as_array().unwrap();
    assert_eq!(entries.len(), 8);
    assert_eq!(inputs["not_ready"].as_array().unwrap().len(), 5);
    assert_eq!(
        entries[0]["contributor_session_ids"],
        json!([case.agents[0].issuer_id])
    );
    assert!(
        q_inputs <= 8,
        "review_batch_inputs should batch tickets/requests/project/manifests/contributors <= 8 queries, got {q_inputs}"
    );
    create_lifecycle_batches(&case, &triage, &ready, entries).await;
    verify_batch_list(&case, &mut counted).await;
}
