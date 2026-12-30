use super::{
    tickets::seed_project,
    upload::{
        app_transfer, operation_result, signed_at, signed_at_with_admission, upload,
        wait_for_transfer_end,
    },
};
use crate::{
    assembly::{Assembly, operation_wait::error_code, response_json, send},
    identity_fixture::PROJECT,
};
use checklist_domain::identity::Digest;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "icon_lease.rs"]
mod lease;

pub(super) const FINDER: &[u8] = include_bytes!("../../fixtures/W3c/icon-finder.png");
const PASTE: &[u8] =
    include_bytes!("../../../checklist-store-media-inspection/fixtures/icon-progressive.jpg");
const DROP: &[u8] =
    include_bytes!("../../../checklist-store-media-inspection/fixtures/icon-lossy-alpha.webp");
const ANIMATED: &[u8] =
    include_bytes!("../../../checklist-store-media-inspection/fixtures/icon-animated.webp");

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: signed uploads, Garage and PostgreSQL"
)]
async fn finder_path_icon_publishes_the_normalized_png() {
    assert_published("finder.png", FINDER, (256, 64)).await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: signed uploads, Garage and PostgreSQL"
)]
async fn pasted_icon_publishes_the_normalized_png() {
    assert_published("clipboard.jpg", PASTE, (256, 85)).await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: signed uploads, Garage and PostgreSQL"
)]
async fn dropped_icon_publishes_the_normalized_png() {
    assert_published("dropped.webp", DROP, (256, 85)).await;
}

async fn assert_published(filename: &str, bytes: &[u8], expected: (u32, u32)) {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let upload = upload(&server, None, filename, "project_icon", bytes).await;
    let normalized: Digest = serde_json::from_value(upload["sha256"].clone()).unwrap();
    assert_ne!(normalized, Digest::hash(bytes));
    assert!((1..=300_000).contains(&upload["size"].as_u64().unwrap()));
    let reply = server
        .owner_command(
            "project_icon_import",
            Some(PROJECT),
            &json!({
                "expected_revision": revision(&server).await,
                "staged_upload": upload["upload_id"],
            }),
        )
        .await;
    let result = operation_result(&server, reply, Some(PROJECT)).await;
    let icon = &result["data"]["icon_asset"];
    assert_eq!(icon["sha256"], json!(normalized));
    assert_eq!(icon["object_id"], upload["object_id"]);
    assert_eq!(icon["width"], expected.0);
    assert_eq!(icon["height"], expected.1);
    assert!(result["data"].get("icon_path").is_none());
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: signed uploads, Garage and PostgreSQL"
)]
async fn invalid_icon_upload_replays_the_rejection_without_linking() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let revision_before = revision(&server).await;
    let corrupt = &FINDER[..20];
    for (name, bytes, code) in [
        (
            "unsupported.svg",
            b"<svg/>".as_slice(),
            "ICON_FORMAT_UNSUPPORTED",
        ),
        ("incomplete.png", corrupt, "ICON_INVALID_IMAGE"),
        ("animation.webp", ANIMATED, "ICON_ANIMATED"),
    ] {
        assert_rejected(&server, name, bytes, code).await;
    }
    assert_eq!(revision(&server).await, revision_before);
}

async fn assert_rejected(server: &Assembly, name: &str, bytes: &[u8], code: &str) {
    let reserved = stage_invalid(server, name, bytes).await;
    let upload = reserved["upload_id"].as_str().unwrap();
    let path = format!("/v1/projects/{PROJECT}/uploads/{upload}/commit");
    let owner = &server.db.owner;
    let admission = server.mint(owner).await;
    let logical = json!({"upload_id":upload});
    for _ in 0..2 {
        let reply = signed_at_with_admission(
            server,
            "upload_commit",
            &path,
            &logical,
            json!({}),
            &admission,
        )
        .await;
        let (status, rejection) = server.terminal(owner, Some(PROJECT), reply).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_rejection(&rejection, admission.id, code);
    }
    let (_, receipt) = response_json(
        server
            .get(&format!("/v1/commands/{}", admission.id), owner)
            .send()
            .await
            .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_rejection(&receipt, admission.id, code);
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.objects WHERE id=$1")
        .bind(Uuid::parse_str(reserved["object_id"].as_str().unwrap()).unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(state, "quarantined");
}

fn assert_rejection(receipt: &Value, command: Uuid, code: &str) {
    assert_eq!(receipt["command_id"], command.to_string());
    assert_eq!(receipt["command_outcome"], "rejected");
    assert_eq!(error_code(receipt), code);
}

async fn stage_invalid(server: &Assembly, name: &str, bytes: &[u8]) -> Value {
    let path = format!("/v1/projects/{PROJECT}/uploads");
    let args =
        json!({"kind":"project_icon","name":name,"size":bytes.len(),"sha256":Digest::hash(bytes)});
    let (_, reservation) = response_json(
        signed_at(server, "upload_reserve", &path, &args, args.clone()).await,
        StatusCode::OK,
    )
    .await;
    let mut data = reservation["data"].clone();
    let transfer = data["transfer"].take();
    let response =
        send(app_transfer(server.transfer(Method::PUT, &transfer)).body(bytes.to_vec())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = crate::assembly::response_bytes(response).await;
    let id = Uuid::parse_str(data["upload_id"].as_str().unwrap()).unwrap();
    wait_for_transfer_end(|| {
        sqlx::query_scalar(
            "SELECT count(*)=1 AND COALESCE(bool_and(a.finished_at IS NOT NULL),false)
             FROM checklist.transfer_grants g JOIN checklist.transfer_admissions a ON a.grant_id=g.id
             WHERE g.upload_id=$1 AND g.method='PUT'",
        ).bind(id).fetch_one(&server.db.pool)
    }).await;
    data
}

async fn revision(server: &Assembly) -> i64 {
    sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
        .bind(PROJECT)
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
}
