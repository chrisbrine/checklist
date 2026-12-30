//! CL-1034 Round 2 real-gateway + real transfer-edge regressions (F1, F2, F3, F4, F7, F8, F9).
#[path = "mock_s3.rs"]
mod mock_s3;

use super::{gateway::Gateway, round2_work::{seed_long_project, seed_work_statuses}, *};
use checklist_domain::identity::{Digest, MachineHost, MachinePlatform};
use checklist_object_operations::backend::BucketNames;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use mock_s3::{EDGE_ORIGIN, EXPORTS, MANAGED, MockS3Server};
use sqlx::ConnectOptions;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const EDGE_HOST: &str = "checklist-objects.nalgrove.home.arpa";
const EDGE_ADDR: &str = "127.0.0.91:9443";
const README_DOCS: &str = include_str!("../../../../../deploy/nalgrove/README.md");

#[checklist_test_pg::pg_test]
async fn real_gateway_covers_auth_admin_query_decoding_work_vault_and_long_selector() {
    let (f, _) = seed_write_fixture().await;
    seed_work_statuses(&f).await;
    let (api, _tls) = Http::with_options(&f, None, true).await;
    let (gateway, _process) = Gateway::start(&f, &api).await;
    let csrf = gateway.establish().await;

    let long_id = format!("gw-u-{}\u{00e9}", "p".repeat(505));
    assert_eq!(long_id.len(), 512);
    seed_long_project(&f, &long_id).await;
    let long_sel = browser_selector::encode(&long_id).unwrap();
    assert_eq!(long_sel.len(), 1027);
    let settings = body(gateway.request(Method::GET, &format!("/v1/projects/{long_sel}/settings"))).await;
    assert!(settings["data"].is_object());
    let over_sel = format!("p1_{}", "70".repeat(513));
    assert_eq!(over_sel.len(), 1029);
    let bad_get = gateway.request(Method::GET, &format!("/v1/projects/{over_sel}/settings")).send().await.unwrap();
    assert!(bad_get.status().is_client_error(), "expected >512B GET refusal, got {}", bad_get.status());
    let bad_post = gateway
        .request(Method::POST, &format!("/v1/projects/{over_sel}/uploads"))
        .header(header::ORIGIN, ORIGIN)
        .header("x-checklist-web-csrf", &csrf);
    let bad_post_resp = json_post(bad_post, json!({"args": {}})).send().await.unwrap();
    assert!(bad_post_resp.status().is_client_error(), "expected >512B POST refusal, got {}", bad_post_resp.status());

    let created = gateway
        .submit_method(
            "task_create", Some(PROJECT),
            &json!({"title": "hello world+1 café a/b", "brief": "Query encoding", "epic_id": "epic", "kind": "question", "readiness": "ready"}),
            &csrf,
        )
        .await;
    let tid = created["result"]["id"].as_str().unwrap();
    let queried = body(gateway.request(
        Method::GET,
        &format!("/v1/queries/task_find_related?project_id={PROJECT}&title=hello+world%2B1+caf%C3%A9+a%2Fb"),
    ))
    .await;
    assert!(queried.to_string().contains(tid), "expected decoded query match for {tid}: {queried}");

    check_auth_enroll_and_host(&f, &gateway, &long_id, &long_sel, &csrf).await;
    check_gateway_work_claim_vault(&gateway, tid, &csrf).await;
}

async fn check_gateway_work_claim_vault(gateway: &Gateway, tid: &str, csrf: &str) {
    let claim = gateway
        .submit_method("work_claim", Some(PROJECT), &json!({"task_id": tid, "phase": "implementation", "expected_revision": 1}), csrf)
        .await;
    assert!(!claim.to_string().contains("claim_token"));
    let attempt = claim["result"]["id"].as_str().unwrap();
    let cp = gateway
        .submit_method("work_checkpoint", Some(PROJECT), &json!({"attempt_id": attempt, "progress": "Gateway checkpoint"}), csrf)
        .await;
    assert_eq!(cp["result"]["id"], attempt);
    let rel = gateway
        .submit_method("work_release", Some(PROJECT), &json!({"attempt_id": attempt, "reason": "Gateway release"}), csrf)
        .await;
    assert_eq!(rel["result"]["id"], tid);
}

async fn check_auth_enroll_and_host(f: &Fixture, gateway: &Gateway, long_id: &str, long_sel: &str, csrf: &str) {
    let owner_enroll = gateway
        .post_owner_json(
            "/v1/auth/owner/enrollments", None,
            &json!({"purpose": "additional_owner", "target": {"issuer_id": "web-owner-2", "fingerprint": "a".repeat(64), "purpose": "owner_signing"}}),
            csrf,
        )
        .await;
    assert_eq!(owner_enroll["proof_kind"], "browser_authelia_session");
    assert!(owner_enroll["result"]["approval_id"].is_string());

    let mut enroll_approval = fixtures::machine_approval(Permission::Write);
    enroll_approval.workspaces[0].id = "gw-enroll-ws".into();
    enroll_approval.workspaces[0].root_ref = "gw-enroll-root".into();
    enroll_approval.workspaces[0].root_fingerprint = Digest::hash(b"gw-enroll-root");
    enroll_approval.workspaces[0].capabilities = ["task_create".into(), "task_edit".into()].into();
    let mach_enroll = gateway
        .post_owner_json(
            "/v1/auth/machines/enrollments", None,
            &json!({"purpose": "machine_enroll", "target": {"issuer_id": "web-machine-2", "fingerprint": "b".repeat(64), "purpose": "machine_attestation"}, "machine": enroll_approval}),
            csrf,
        )
        .await;
    assert_eq!(mach_enroll["proof_kind"], "browser_authelia_session");
    assert!(mach_enroll["result"]["approval_id"].is_string());

    let key = Key::new();
    let mut approval = fixtures::machine_approval(Permission::Write);
    approval.workspaces[0].id = "gw-admin-workspace".into();
    approval.workspaces[0].root_ref = "gw-admin-root".into();
    approval.workspaces[0].root_fingerprint = Digest::hash(b"gw-admin-root");
    let machine = f.enroll_approved_machine("gw-admin-machine", &key, approval).await;
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         VALUES ($1, $2, 1, '[\"task_edit\"]'::jsonb)",
    )
    .bind(long_id)
    .bind(&machine.issuer_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let computer_id = Uuid::new_v4();
    let host = MachineHost { computer_id, name: "Studio Box".into(), platform: MachinePlatform::Linux };
    let assoc = gateway
        .post_owner_json(&format!("/v1/auth/issuers/{}/host", machine.issuer_id), None, &json!({"host": host}), csrf)
        .await;
    assert_eq!(assoc["result"]["issuer_id"], machine.issuer_id);
    let renamed = gateway
        .post_owner_json(&format!("/v1/auth/computers/{computer_id}/rename"), None, &json!({"name": "Studio Box 2"}), csrf)
        .await;
    assert_eq!(renamed["result"]["host"]["name"], "Studio Box 2");
    check_auth_grants_and_revoke(gateway, &machine.issuer_id, long_id, long_sel, csrf).await;
}

async fn check_auth_grants_and_revoke(gateway: &Gateway, issuer_id: &str, long_id: &str, long_sel: &str, csrf: &str) {
    let unicode_grant = gateway
        .post_owner_json(&format!("/v1/auth/project-grants/{long_sel}/{issuer_id}/revoke"), Some(long_id), &json!({}), csrf)
        .await;
    assert_eq!(unicode_grant["result"]["issuer_id"], issuer_id);
    assert_eq!(unicode_grant["result"]["project_id"], long_id);
    let grants = gateway
        .post_owner_json(
            &format!("/v1/auth/issuers/{issuer_id}/grants"), None,
            &json!({"capabilities": ["task_edit", "task_create"], "all_projects": false}), csrf,
        )
        .await;
    assert_eq!(grants["proof_kind"], "browser_authelia_session");
    let proj_sel = browser_selector::encode(PROJECT).unwrap();
    let revoked_grant = gateway
        .post_owner_json(&format!("/v1/auth/project-grants/{proj_sel}/{issuer_id}/revoke"), None, &json!({}), csrf)
        .await;
    assert_eq!(revoked_grant["result"]["issuer_id"], issuer_id);
    let revoked_issuer = gateway
        .post_owner_json(&format!("/v1/auth/issuers/{issuer_id}/revoke"), None, &json!({}), csrf)
        .await;
    assert_eq!(revoked_issuer["result"]["issuer_id"], issuer_id);
}

#[checklist_test_pg::pg_test]
async fn real_gateway_and_transfer_edge_complete_browser_upload_reissue_and_commit() {
    let (f, _) = seed_write_fixture().await;
    let s3 = MockS3Server::start().await;
    let (api, _tls) = Http::with_options(&f, Some(s3.services(&f)), true).await;
    let edge_dsn = create_edge_role(&f).await;
    let (edge_addr, edge_pem, _edge_task) = start_real_edge(&f, &edge_dsn, s3.addr).await;
    let (gateway, _process) = Gateway::start_with_objects(&f, &api, Some((edge_addr, &edge_pem))).await;
    assert_ne!(gateway.issuer, OWNER_PRINCIPAL);
    let csrf = gateway.establish().await;

    let payload = b"browser owner upload bytes for CL-1034 F2+F7";
    let sha = Digest::hash(payload).to_string();
    let proj_sel = browser_selector::encode(PROJECT).unwrap();
    let reserve = gateway
        .post_owner_json(
            &format!("/v1/projects/{proj_sel}/uploads"), Some(PROJECT),
            &json!({"task_id": "ticket-one", "kind": "attachment", "name": "shot.png", "size": payload.len(), "sha256": sha}),
            &csrf,
        )
        .await;
    assert_eq!(reserve["proof_kind"], "browser_authelia_session");
    let upload_id = reserve["result"]["upload_id"].as_str().unwrap().to_owned();
    let reservation_cmd = reserve["command_id"].as_str().unwrap().to_owned();
    assert_proxy_only_transfer(&reserve["result"]["transfer"], &upload_id);

    let reissued = gateway
        .post_owner_json(
            &format!("/v1/projects/{proj_sel}/uploads/{upload_id}/reissue"), Some(PROJECT),
            &json!({"reservation_command_id": reservation_cmd, "object_version": 1, "sha256": sha}),
            &csrf,
        )
        .await;
    assert_proxy_only_transfer(&reissued["data"]["transfer"], &upload_id);
    let put_path = reissued["data"]["transfer"]["path"].as_str().unwrap();
    let put_token = reissued["data"]["transfer"]["upload_token"].as_str().unwrap();

    let put = gateway.put_upload(put_path, put_token, payload.to_vec(), "image/png", &csrf).await;
    assert_eq!(put["data"]["uploaded"], true);
    assert_eq!(put["data"]["bytes"], payload.len());
    wait_transfer_finished(&f, Uuid::parse_str(&upload_id).unwrap()).await;

    let commit = gateway
        .post_owner_json(&format!("/v1/projects/{proj_sel}/uploads/{upload_id}/commit"), Some(PROJECT), &json!({}), &csrf)
        .await;
    assert_eq!(commit["proof_kind"], "browser_authelia_session");
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.uploads WHERE id=$1")
        .bind(Uuid::parse_str(&upload_id).unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, "published");
    check_unicode_upload_selectors(&f, &gateway, payload.len(), &sha, &csrf).await;
}

async fn check_unicode_upload_selectors(
    f: &Fixture, gateway: &Gateway, len: usize, sha: &str, csrf: &str,
) {
    // 255-byte Unicode project ID (max S3 locator segment, 513-byte p1_ selector -> 259-byte
    // percent-encoded segment) succeeds on upload reserve POST through real gateway & ingress.
    let uni_id = format!("up-u-{}\u{00e9}", "q".repeat(248));
    assert_eq!(uni_id.len(), 255);
    seed_long_project(f, &uni_id).await;
    let uni_sel = browser_selector::encode(&uni_id).unwrap();
    assert_eq!(uni_sel.len(), 513);
    let uni_reserve = gateway
        .post_owner_json(
            &format!("/v1/projects/{uni_sel}/uploads"), Some(&uni_id),
            &json!({"kind": "project_icon", "name": "icon.png", "size": len, "sha256": sha}),
            csrf,
        )
        .await;
    assert_eq!(uni_reserve["proof_kind"], "browser_authelia_session");
    assert!(uni_reserve["result"]["upload_id"].is_string());

    // 512-byte Unicode project ID (1027-byte p1_ selector -> 516-byte percent-encoded segment)
    // passes gateway & private ingress dispatch cleanly (reaching the native upload handler
    // rather than failing with 401/403 route refusal).
    let max_uni_id = format!("up-m-{}\u{00e9}", "r".repeat(505));
    assert_eq!(max_uni_id.len(), 512);
    seed_long_project(f, &max_uni_id).await;
    let max_uni_sel = browser_selector::encode(&max_uni_id).unwrap();
    assert_eq!(max_uni_sel.len(), 1027);
    let max_req = gateway
        .request(Method::POST, &format!("/v1/projects/{max_uni_sel}/uploads"))
        .header(header::ORIGIN, ORIGIN)
        .header("x-checklist-web-csrf", csrf);
    let max_resp = json_post(max_req, json!({
        "project_id": max_uni_id,
        "args": {"kind": "project_icon", "name": "icon.png", "size": len, "sha256": sha}
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(max_resp.status(), StatusCode::BAD_REQUEST);
    let max_body: Value = serde_json::from_slice(&max_resp.bytes().await.unwrap()).unwrap();
    assert_eq!(max_body["error"]["code"], "INVALID_INPUT");
}

fn assert_proxy_only_transfer(transfer: &Value, upload_id: &str) {
    let map = transfer.as_object().expect("transfer must be JSON object");
    assert_eq!(map.get("method").and_then(Value::as_str), Some("PUT"));
    assert!(map.get("path").and_then(Value::as_str).is_some_and(|p| p.ends_with(upload_id)));
    assert!(map.get("upload_token").and_then(Value::as_str).is_some());
    assert!(map.get("url").is_none(), "must never expose internal S3 URL: {transfer}");
    assert!(map.get("headers").is_none(), "must never expose internal grant headers: {transfer}");
}

async fn wait_transfer_finished(f: &Fixture, upload_id: Uuid) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let done: bool = sqlx::query_scalar(
                "SELECT count(*)>=1 AND bool_and(a.finished_at IS NOT NULL)
                 FROM checklist.transfer_grants g JOIN checklist.transfer_admissions a ON a.grant_id=g.id
                 WHERE g.upload_id=$1 AND g.method='PUT'",
            )
            .bind(upload_id).fetch_one(&f.pool).await.unwrap();
            if done { return; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("transfer admission finished");
}

async fn create_edge_role(f: &Fixture) -> String {
    let tag = Uuid::new_v4().simple().to_string();
    let (api, rec, dump, edge, login) = (
        format!("r2_api_{tag}"), format!("r2_rec_{tag}"), format!("r2_dump_{tag}"),
        format!("r2_edge_{tag}"), format!("r2_login_{tag}"),
    );
    let mut tx = f.pool.begin().await.unwrap();
    for role in [&api, &rec, &dump, &edge, &login] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE ROLE {role} LOGIN"))).execute(&mut *tx).await.unwrap();
    }
    const END: &str = "checklist.lock_portable_transfer(uuid, uuid, text, bigint) TO :\"edge\";";
    let base = README_DOCS.split_once("-- Admission, authority checks and retained object lookups.").unwrap().1.split_once(END).unwrap().0;
    let base_sql = format!("GRANT USAGE ON SCHEMA checklist TO {edge}; {base}{END}").replace(":\"edge\"", &edge);
    sqlx::raw_sql(sqlx::AssertSqlSafe(base_sql)).execute(&mut *tx).await.unwrap();
    let delta = README_DOCS.split_once("**070215 grant delta** (objects profile)\n\n```sql\n").unwrap().1.split_once("```").unwrap().0;
    let delta_sql = [("api", &api), ("recovery", &rec), ("dump", &dump), ("edge", &edge), ("api_login", &login)]
        .into_iter().fold(delta.to_owned(), |s, (k, v)| s.replace(&format!(":\"{k}\""), v));
    sqlx::raw_sql(sqlx::AssertSqlSafe(delta_sql)).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let mut uri = f.pool.connect_options().to_url_lossy();
    uri.set_username(&edge).unwrap();
    uri.to_string()
}

async fn start_real_edge(f: &Fixture, edge_dsn: &str, backend_addr: SocketAddr) -> (SocketAddr, String, JoinHandle<()>) {
    let cert = rcgen::generate_simple_self_signed(vec![EDGE_HOST.to_owned()]).unwrap();
    let pem = cert.cert.pem();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        pem.as_bytes().to_vec(), cert.signing_key.serialize_pem().into_bytes(),
    ).await.unwrap();
    let id = f.store.identity();
    let authority = Authority::connect(edge_dsn, id.server_id, id.incarnation, None).await.unwrap();
    let edge = Arc::new(Edge::new(authority, backend_addr, EDGE_ORIGIN, BucketNames::new(MANAGED, EXPORTS).unwrap(), (*tls.get_inner()).clone()).unwrap());
    let listener = TcpListener::bind(EDGE_ADDR).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((peer, _)) = listener.accept().await { edge.accept(peer); }
    });
    (addr, pem, task)
}
