use super::{FINDER, revision, seed_project, upload};
use crate::{
    assembly::{Assembly, binding, json_response, response_bytes, send},
    identity_fixture::{Fixture, OTHER_PROJECT, PROJECT},
};
use axum::{Json, response::IntoResponse};
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use checklist_store_identity::Credentials;
use checklist_store_projects::Read;
use reqwest::{Method, RequestBuilder, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};
use tokio::task::JoinHandle;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
#[ignore = "needs a disposable PostgreSQL 19 fixture, no object server required"]
async fn icon_lease_issuance_fences_exact_reference_and_grant() {
    let fixture = Fixture::new().await;
    let icon = seed_icon_reference(&fixture).await;
    let catalog = catalog_row(&fixture).await;
    assert_eq!(catalog["grant_generation"], 1);
    assert_eq!(catalog["icon_asset"]["id"], "legacy-icon-id");
    assert_eq!(catalog["icon_asset"]["object_id"], json!(icon.object_id));
    assert_eq!(catalog["icon_asset"]["object_version"], icon.object_version);
    assert_eq!(catalog["icon_asset"]["availability"], "available");
    let (address, serving) = start_component(&fixture).await;
    let client = reqwest::Client::new();
    let request = |project, version| {
        let mut url = Url::parse(&format!(
            "http://{address}/v1/projects/{project}/icon/lease"
        ))
        .unwrap();
        url.query_pairs_mut().extend_pairs([
            ("object_id", icon.object_id.to_string()),
            ("object_version", format!("{version}")),
            (
                "sha256",
                Digest::from_slice(&icon.sha256).unwrap().to_string(),
            ),
        ]);
        client.get(url).bearer_auth(&fixture.owner.access_token)
    };
    let version = icon.object_version;
    let (headers, body) = json_response(request(PROJECT, version), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body["data"]["size"], 4);
    assert_eq!(body["data"]["object_id"], json!(icon.object_id));
    assert!(body["data"]["transfer"]["url"].is_string());
    json_response(request(OTHER_PROJECT, version), StatusCode::NOT_FOUND).await;
    json_response(request(PROJECT, version + 1), StatusCode::NOT_FOUND).await;

    sqlx::query("UPDATE checklist.object_references SET active=false WHERE object_id=$1")
        .bind(icon.object_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    json_response(request(PROJECT, version), StatusCode::NOT_FOUND).await;
    let retired = catalog_row(&fixture).await;
    assert_eq!(retired["icon_asset"]["availability"], "unavailable");
    assert!(retired["icon_asset"].get("object_id").is_none());

    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1 AND project_id=$2")
        .bind(&fixture.owner.issuer_id).bind(PROJECT).execute(&fixture.pool).await.unwrap();
    json_response(request(PROJECT, version), StatusCode::FORBIDDEN).await;
    serving.abort();
}

async fn start_component(fixture: &Fixture) -> (SocketAddr, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = checklist_api_objects::object_routes::router(
        fixture.service.clone(),
        fixture.pool.clone(),
        component_objects(fixture),
        |_, body| Json(body.clone()).into_response(),
        &[0; 32],
        |_, _| None,
    );
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, serving)
}

async fn catalog_row(fixture: &Fixture) -> Value {
    let catalog = fixture
        .service
        .read_project_resource(&fixture.owner.access_token, Read::Projects, &json!({}))
        .await
        .unwrap();
    let rows = catalog.data["projects"].as_array().unwrap();
    let unrelated = rows.iter().find(|row| row["id"] == OTHER_PROJECT).unwrap();
    assert!(unrelated.get("icon_asset").is_none());
    rows.iter()
        .find(|row| row["id"] == PROJECT)
        .unwrap()
        .clone()
}

fn component_objects(fixture: &Fixture) -> (Arc<Objects>, Arc<Maintenance>) {
    let buckets = BucketNames::new("synthetic-icons", "synthetic-exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: "http://127.0.0.1:1",
            region: "garage",
            key: "synthetic-key",
            secret: "synthetic-secret",
            ca: None,
        },
        buckets.clone(),
        fixture.pool.clone(),
    )
    .unwrap();
    let signer = Signer::new(
        "https://127.0.0.1:1",
        "garage",
        "synthetic-key",
        "synthetic-secret",
        buckets.clone(),
    )
    .unwrap();
    let objects = Objects::new(buckets, maintenance.clone(), Some(signer));
    (Arc::new(objects), Arc::new(maintenance))
}

struct SeededIcon {
    object_id: Uuid,
    object_version: i64,
    sha256: [u8; 32],
}

async fn seed_icon_reference(fixture: &Fixture) -> SeededIcon {
    let object_id = Uuid::new_v4();
    let sha256: [u8; 32] = Digest::hash(b"test").as_bytes().try_into().unwrap();
    let key = format!("projects/{PROJECT}/shared/project_icon/{object_id}/v1/icon");
    let legacy = json!({"id":"legacy-icon-id","sha256":Digest::hash(b"test"),"width":1,"height":1});
    sqlx::query("UPDATE checklist.projects SET details=details || jsonb_build_object('icon_asset',$2::jsonb) WHERE id=$1")
        .bind(PROJECT).bind(legacy).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects (id,object_series_id,project_id,kind,revision,object_version,
               bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'project_icon',1,1,'synthetic-icons',$3,'icon',4,$4,'available',now(),now())",
    ).bind(object_id).bind(PROJECT).bind(key).bind(sha256.as_slice()).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,active)
         VALUES ($1,'project',$2,'icon',$2,true)",
    ).bind(object_id).bind(PROJECT).execute(&fixture.pool).await.unwrap();
    SeededIcon {
        object_id,
        object_version: 1,
        sha256,
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2 assembled icon lease"
)]
async fn icon_lease_owner_and_agent_read_exact_managed_bytes() {
    let (server, icon) = published().await;
    let owner = &server.db.owner;
    let agent = reader(&server).await;
    for (caller, transfer_status) in [
        (owner, StatusCode::OK),
        (&agent, StatusCode::PARTIAL_CONTENT),
    ] {
        let mut lease = authorized_lease(&server, caller, &icon).await;
        let transfer = lease["transfer"].take();
        let fetched = send(server.transfer(Method::GET, &transfer)).await;
        assert_eq!(fetched.status(), transfer_status);
        let bytes = response_bytes(fetched).await;
        assert_eq!(bytes.len(), lease["size"].as_u64().unwrap() as usize);
        assert_eq!(json!(Digest::hash(&bytes)), icon["sha256"]);
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2 assembled icon lease"
)]
async fn icon_lease_stale_or_foreign_identity_is_refused() {
    let (server, mut icon) = published().await;
    let owner = &server.db.owner;
    let agent = reader(&server).await;
    json_response(
        request(&server, owner, OTHER_PROJECT, &icon),
        StatusCode::NOT_FOUND,
    )
    .await;
    json_response(
        request(&server, &agent, OTHER_PROJECT, &icon),
        StatusCode::FORBIDDEN,
    )
    .await;
    let version = icon["object_version"].as_i64().unwrap();
    icon["object_version"] = json!(version + 1);
    json_response(
        request(&server, owner, PROJECT, &icon),
        StatusCode::NOT_FOUND,
    )
    .await;
    icon["object_version"] = json!(version);
    let mut wrong_hash = icon.clone();
    wrong_hash["sha256"] = json!(Digest::hash(b"synthetic mismatched sha256"));
    json_response(
        request(&server, owner, PROJECT, &wrong_hash),
        StatusCode::NOT_FOUND,
    )
    .await;

    let old = authorized_lease(&server, owner, &icon).await;
    let replacement = publish(&server).await;
    assert_ne!(replacement["object_id"], icon["object_id"]);
    authorized_lease(&server, owner, &replacement).await;
    json_response(
        request(&server, owner, PROJECT, &icon),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_transfer_refused(&server, &old).await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2 assembled icon lease"
)]
async fn icon_lease_revocation_and_clear_fence_existing_capabilities() {
    let (server, icon) = published().await;
    let owner = &server.db.owner;
    let agent = reader(&server).await;
    let agent_lease = authorized_lease(&server, &agent, &icon).await;
    server.revoke(&agent, Some(PROJECT)).await;
    let (_, refused) = json_response(
        request(&server, &agent, PROJECT, &icon),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    assert_eq!(refused["error"]["code"], "UNAUTHENTICATED");
    assert_transfer_refused(&server, &agent_lease).await;

    let owner_lease = authorized_lease(&server, owner, &icon).await;
    let cleared = server
        .owner_command(
            "project_icon_clear",
            Some(PROJECT),
            &json!({"expected_revision":revision(&server).await}),
        )
        .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    json_response(
        request(&server, owner, PROJECT, &icon),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_transfer_refused(&server, &owner_lease).await;
}

async fn assert_transfer_refused(server: &Assembly, lease: &Value) {
    let response = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn published() -> (Assembly, Value) {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let icon = publish(&server).await;
    (server, icon)
}

async fn publish(server: &Assembly) -> Value {
    let upload = upload(server, None, "finder.png", "project_icon", FINDER).await;
    let reply = server
        .owner_command(
            "project_icon_import",
            Some(PROJECT),
            &json!({
                "expected_revision": revision(server).await,
                "staged_upload": upload["upload_id"],
            }),
        )
        .await;
    let result = super::operation_result(server, reply, Some(PROJECT)).await;
    result["data"]["icon_asset"].clone()
}

async fn reader(server: &Assembly) -> Credentials {
    let capabilities = ["project_list"];
    let (key, machine) = server.machine(&capabilities).await;
    let binding = binding("reviewer", "project-icon-reader", &capabilities);
    server.enroll(&machine, &key, &binding).await
}

async fn authorized_lease(server: &Assembly, caller: &Credentials, icon: &Value) -> Value {
    let (_, catalog) = json_response(server.get("/v1/projects", caller), StatusCode::OK).await;
    let project = catalog["data"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == PROJECT)
        .unwrap();
    assert_eq!(project["grant_generation"], 1);
    assert_eq!(project["icon_asset"], *icon);
    let (headers, body) =
        json_response(request(server, caller, PROJECT, icon), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let lease = &body["data"];
    assert_eq!(lease["project_id"], PROJECT);
    for field in ["object_id", "object_version", "sha256"] {
        assert_eq!(lease[field], icon[field], "{field}");
    }
    assert!(lease["transfer"]["expires_at"].is_string());
    lease.clone()
}

fn request(server: &Assembly, caller: &Credentials, project: &str, icon: &Value) -> RequestBuilder {
    let version = icon["object_version"].to_string();
    server.get_query(
        &format!("/v1/projects/{project}/icon/lease"),
        caller,
        &[
            ("object_id", icon["object_id"].as_str().unwrap()),
            ("object_version", &version),
            ("sha256", icon["sha256"].as_str().unwrap()),
        ],
    )
}
