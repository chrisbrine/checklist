use super::operation_result;
use crate::assembly::{Assembly, binding, json_response, send};
use reqwest::{Method, StatusCode, Url};
use serde_json::json;

pub(super) async fn rust_client_requires_the_configured_ca_and_certificate_name() {
    use checklist_client::transport::{Endpoint, Trust};
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

    let server = Assembly::start().await;
    Endpoint::new(&server.origin, Trust::PemRoots(server.ca_pem()))
        .unwrap()
        .check_health()
        .await
        .expect("explicit CA authenticates the TLS endpoint");
    assert!(
        Endpoint::new(&server.origin, Trust::Platform)
            .unwrap()
            .check_health()
            .await
            .is_err()
    );

    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let unrelated = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap())
        .unwrap()
        .pem();
    assert!(
        Endpoint::new(&server.origin, Trust::PemRoots(unrelated.as_bytes()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );

    let mut wrong_name = Url::parse(&server.origin).unwrap();
    wrong_name.set_host(Some("localhost")).unwrap();
    assert!(
        Endpoint::new(wrong_name.as_str(), Trust::PemRoots(server.ca_pem()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
}

pub(super) async fn bootstrap_service_identity_and_installation_backup_retention() {
    let server = Assembly::start().await;
    let (_, service) =
        json_response(server.request(Method::GET, "/v1/service"), StatusCode::OK).await;
    let installation = server.db.store.identity();
    assert_eq!(
        service["data"]["server_id"],
        installation.server_id.to_string()
    );
    assert_eq!(
        service["data"]["incarnation"],
        installation.incarnation.to_string()
    );
    assert!(
        service["data"]["authority_epoch"]
            .as_i64()
            .is_some_and(|epoch| epoch > 0)
    );
    assert_eq!(service["data"]["transfer_origin"], server.transfer_origin);
    let caps = service["data"]["capabilities"]
        .as_array()
        .expect("service capabilities");
    for name in [
        "command_admissions",
        "events",
        "mcp",
        "owner_reauth",
        "presigned_transfers",
    ] {
        assert!(
            caps.iter().any(|cap| cap == name),
            "missing capability {name}"
        );
    }
    let (_, orchestrator) = json_response(
        server.get("/v1/orchestrator", &server.db.owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(orchestrator["data"]["revision"], 0);

    check_backup_retention(&server).await;
}

async fn check_backup_retention(server: &Assembly) {
    let owner = &server.db.owner;
    let route = "/v1/queries/backup_retention_get";
    let call = || server.get(route, owner);
    let (_, initial) = json_response(call(), StatusCode::OK).await;
    assert_eq!(initial["data"]["backup_keep_count"], 2);
    let method = "backup_retention_set";
    let invalid = server
        .owner_command(method, None, &json!({"backup_keep_count":1.5}))
        .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    check_worker_retention_denials(server, route, method).await;
    let changed = server
        .owner_command(method, None, &json!({"backup_keep_count":1}))
        .await;
    let reply = operation_result(server, changed, None).await;
    if let Some(count) = reply["data"]["backup_keep_count"].as_u64() {
        assert_eq!(count, 1);
    }
    let (_, retained) = json_response(call(), StatusCode::OK).await;
    assert_eq!(retained["data"]["backup_keep_count"], 1);
}

async fn check_worker_retention_denials(server: &Assembly, route: &str, method: &str) {
    let (key, machine) = server
        .machine(&["backup_retention_get", "backup_retention_set"])
        .await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding(
                "worker",
                "backup-worker",
                &["backup_retention_get", "backup_retention_set"],
            ),
        )
        .await;
    let denied_read = send(server.get(route, &worker)).await;
    assert_eq!(denied_read.status(), StatusCode::FORBIDDEN);
    let admission = server.mint(&worker).await;
    let denied = send(server.command(
        method,
        None,
        &json!({"backup_keep_count":1}),
        &worker,
        &admission,
    ))
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
}
