use crate::{
    identity_fixture::PROJECT,
    scenarios::{Case, auth, denied, id},
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use uuid::Uuid;

const BUILD: &str = "checklist-fixture-build-17";

pub(crate) async fn retained_runner_report() {
    let case = Case::new().await;
    let task = installed_task(&case).await;
    let claim = case.claim(&task, 0).await;
    let add = "attachment_add";
    let report = publish(&case, &task, 1, BUILD, add).await;
    let contributor = publish(&case, &task, 0, BUILD, add).await;
    let other_build = publish(&case, &task, 2, "checklist-fixture-build-170", add).await;
    let revoked = publish(&case, &task, 3, BUILD, add).await;
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(&case.agents[3].issuer_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();

    for unusable in [&contributor, &other_build, &revoked] {
        assert_eq!(
            denied(
                case.command(0, "work_submit", submission(&claim, unusable))
                    .await
            ),
            "EVIDENCE_STALE"
        );
        assert_eq!(case.status(&task).await, "active");
    }
    let mut changed_digest = report.clone();
    changed_digest["sha256"] = json!(Digest::hash(b"different bytes"));
    assert_eq!(
        denied(
            case.command(0, "work_submit", submission(&claim, &changed_digest))
                .await
        ),
        "EVIDENCE_STALE"
    );

    assert_submission(&case, &task, &claim, &report).await;
}

pub(crate) async fn retained_reviewer_report() {
    let case = Case::new().await;
    let task = installed_task(&case).await;
    let claim = case.claim(&task, 0).await;
    let renamed = publish(
        &case,
        &task,
        1,
        "checklist-fixture-build-16",
        "review_evidence_add",
    )
    .await;
    assert_eq!(
        denied(
            case.command(0, "work_submit", submission(&claim, &renamed))
                .await
        ),
        "EVIDENCE_STALE"
    );
    let report = publish(&case, &task, 1, BUILD, "review_evidence_add").await;
    assert_submission(&case, &task, &claim, &report).await;
}

pub(crate) async fn rejects_unproved_publications() {
    let case = Case::new().await;
    let task = installed_task(&case).await;
    let claim = case.claim(&task, 0).await;
    let detached = publish(&case, &task, 1, BUILD, "attachment_add").await;
    let replacement = publish(&case, &task, 1, BUILD, "attachment_add").await;
    let unbound = publish(&case, &task, 2, BUILD, "attachment_add").await;
    let no_attachment_operation = publish(&case, &task, 3, BUILD, "upload_commit").await;
    change_publication_state(&case, &detached, &replacement).await;
    sqlx::query("DELETE FROM checklist.identity_broker_sessions WHERE session_id=$1")
        .bind(&case.agents[2].issuer_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    for invalid in [&detached, &replacement, &unbound, &no_attachment_operation] {
        let result = case
            .command(0, "work_submit", submission(&claim, invalid))
            .await;
        assert_eq!(denied(result), "EVIDENCE_STALE");
        assert_eq!(case.status(&task).await, "active");
    }
}

async fn change_publication_state(case: &Case, detached: &Value, replacement: &Value) {
    let detached_id = detached["attachment_id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.object_references SET active=false WHERE project_id=$1 AND ref_id=$2",
    )
    .bind(PROJECT)
    .bind(detached_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.uploads SET previous_object_id=$1::text::uuid WHERE object_id=$2::text::uuid")
        .bind(detached_id)
        .bind(replacement["attachment_id"].as_str().unwrap())
        .execute(&case.fixture.pool)
        .await
        .unwrap();
}

async fn installed_task(case: &Case) -> Value {
    let task = case.task("Installed upload qualification").await;
    sqlx::query(
        "UPDATE checklist.tickets SET details=details||'{\"acceptance\":[\"Observe the installed build.\"]}'
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&task))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    task
}

async fn assert_submission(case: &Case, task: &Value, claim: &Value, report: &Value) {
    let value = case
        .command(0, "work_submit", submission(claim, report))
        .await
        .unwrap();
    assert_eq!(value["task"]["id"], task["id"]);
    assert_eq!(case.status(task).await, "review");
}

fn submission(claim: &Value, report: &Value) -> Value {
    let mut args = auth(claim);
    args["acceptance_revision"] = 1.into();
    args["evidence_manifest"] = json!({"kind":"artifact","installed_build_id":BUILD,
        "artifact_refs":[{"artifact_id":report["attachment_id"],"sha256":report["sha256"]}]});
    args["acceptance_evidence"] =
        json!([{"item":0,"observation":"installed","evidence_refs":[report]}]);
    args
}

async fn publish(
    case: &Case,
    task: &Value,
    agent: usize,
    description: &str,
    method: &str,
) -> Value {
    let id_value = Uuid::new_v4();
    let attachment = id_value.to_string();
    let issuer = &case.agents[agent];
    let hash = Digest::hash(b"Synthetic installed check-runner report");
    // This is the persisted shape from managed attachment_add before reporter
    // session lookup. The mutable visible description has since been edited.
    sqlx::query(include_str!("runner_publication.sql"))
        .bind(PROJECT)
        .bind(id(task))
        .bind(id_value)
        .bind(&issuer.issuer_id)
        .bind(issuer.issuer_generation.parse::<i64>().unwrap())
        .bind(hash.as_bytes())
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4().to_string())
        .bind(description)
        .bind(method)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    json!({"kind":"check_runner_report","attachment_id":attachment,"sha256":hash,"build_id":BUILD})
}
