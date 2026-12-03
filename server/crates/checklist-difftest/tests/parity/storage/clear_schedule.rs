use super::{
    queued_ticket, seed_project, signed_at, upload,
    worker::{PrivateWorker, private_worker},
};
use crate::{
    assembly::{Assembly, json_response, response_json, send},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn clear_schedule_pages_stay_frozen_and_signed_apply_rechecks_current_state() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Frozen clear schedule").await;
    age_uploaded_objects(&server, &ticket).await;
    let route = format!("/v1/projects/{PROJECT}/objects/clear-schedule");
    let first_page = check_frozen_pages(&server, &route, &ticket).await;
    let job = apply_clear_schedule(&server, &route, &first_page["data"]).await;
    check_clear_result(&server, &route, &job).await;
}

async fn age_uploaded_objects(server: &Assembly, ticket: &str) {
    let first = upload(
        server,
        Some(ticket),
        "first.txt",
        "attachment",
        b"exact one",
    )
    .await;
    let second = upload(
        server,
        Some(ticket),
        "second.txt",
        "attachment",
        b"exact two",
    )
    .await;
    let objects: Vec<uuid::Uuid> = [
        first["object_id"].as_str().unwrap(),
        second["object_id"].as_str().unwrap(),
    ]
    .into_iter()
    .map(|id| uuid::Uuid::parse_str(id).unwrap())
    .collect();
    // Model an aged historical import without falsifying a backup or read lease.
    sqlx::query(
        "UPDATE checklist.objects SET retain_until=statement_timestamp()-interval '1 day'
        WHERE project_id=$1 AND id=ANY($2)",
    )
    .bind(PROJECT)
    .bind(&objects)
    .execute(&server.db.pool)
    .await
    .unwrap();
}

async fn check_frozen_pages(server: &Assembly, route: &str, ticket: &str) -> Value {
    let owner = &server.db.owner;
    let (_, first_page) = json_response(
        server.get_query(route, owner, &[("ticket_id", ticket), ("limit", "1")]),
        StatusCode::OK,
    )
    .await;
    let page = &first_page["data"];
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    let cursor = page["next_cursor"]
        .as_str()
        .expect("scoped schedule continuation");
    let old_policy = page["items"][0]["policy_revision"].clone();
    let policy = server
        .owner_command(
            "project_settings_save",
            Some(PROJECT),
            &json!({
                "expected_revision":1,"policy":{"agent_rule_changes":"allowed"},
            }),
        )
        .await;
    assert_eq!(policy.status(), StatusCode::OK);
    let (_, second_page) = json_response(
        server.get_query(route, owner, &[("cursor", cursor), ("limit", "1")]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second_page["data"]["digest"], page["digest"]);
    assert_eq!(
        second_page["data"]["items"][0]["policy_revision"],
        old_policy
    );
    assert_eq!(second_page["data"]["has_more"], false);
    assert_ne!(
        page["items"][0]["id"],
        second_page["data"]["items"][0]["id"]
    );
    let foreign = send(server.get_query(
        &format!("/v1/projects/{OTHER_PROJECT}/objects/clear-schedule"),
        owner,
        &[("cursor", cursor)],
    ))
    .await;
    assert!(!foreign.status().is_success());

    first_page
}

async fn apply_clear_schedule(server: &Assembly, route: &str, page: &Value) -> String {
    let id = page["id"].as_str().expect("immutable clear schedule ID");
    let digest = page["digest"]
        .as_str()
        .expect("exact clear schedule digest");
    let path = format!("{route}/{id}/apply");
    let method = "clear_schedule_apply";
    let tampered = "0".repeat(64);
    let wrong = signed_at(
        server,
        method,
        &path,
        &json!({"schedule_id":id,"digest":tampered}),
        json!({"digest":tampered}),
    )
    .await;
    assert!(!wrong.status().is_success());
    let exact = signed_at(
        server,
        method,
        &path,
        &json!({"schedule_id":id,"digest":digest}),
        json!({"digest":digest}),
    )
    .await;
    let (_, receipt) = response_json(exact, StatusCode::OK).await;
    let job = receipt["data"]["job_id"]
        .as_str()
        .expect("admitted clear schedule job");
    job.to_owned()
}

async fn check_clear_result(server: &Assembly, route: &str, job: &str) {
    let result = format!("{route}/results/{job}");
    let (mut worker, _) = private_worker(server).await;
    let result = tokio::time::timeout(
        Duration::from_secs(12),
        wait_for_processed_scope(server, &result, &mut worker),
    )
    .await
    .expect("assembled clear worker processed the exact scope");
    assert_eq!(result["data"]["removed_bytes"], 0);
    assert!(
        result["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] != "cleared")
    );
}

async fn wait_for_processed_scope(
    server: &Assembly,
    result: &str,
    worker: &mut PrivateWorker,
) -> Value {
    let owner = &server.db.owner;
    loop {
        worker.ensure_running();
        let (_, result) = json_response(server.get(result, owner), StatusCode::OK).await;
        if result["data"]["processed_count"] == 2 {
            return result;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
