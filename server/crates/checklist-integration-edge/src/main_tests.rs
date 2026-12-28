//! Unit tests for `checklist-integration-edge`'s `build_edge_service`.

use std::sync::atomic::Ordering;

use checklist_integration_core::{CredentialKind, IntegrationRefusalCode};
use checklist_integration_edge as edge;

use super::build_edge_service;
use super::main_test_support::{
    TempDir, TestCa, make_cfg, spawn_mock_gitea, stage_req, validate_gitea,
};

#[tokio::test]
async fn build_edge_service_registers_all_providers_and_stages_tokens() {
    let dir = TempDir::new("cl937-reg");
    let (pub_ca, fleet_ca) = (TestCa::new("Pub CA"), TestCa::new("Fleet CA"));
    let cfg = make_cfg(&dir.0, Some(&pub_ca.ca_pem), Some(&fleet_ca.ca_pem), None);
    let svc = build_edge_service(&cfg).expect("build_edge_service");
    assert!(svc.health().ready);
    let catalog = edge::catalog::shared_provider_registry();
    let expected: Vec<_> = catalog
        .manifests()
        .into_iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(svc.health().registered_providers, expected);
    for (pid, ck, host, tok) in [
        (
            "gitea",
            CredentialKind::BotToken,
            Some("git.nalgrove.home.arpa"),
            "gt_tok",
        ),
        ("github", CredentialKind::FineGrainedPat, None, "github_pat"),
        (
            "sentry",
            CredentialKind::InternalIntegrationToken,
            None,
            "sntrys_tok",
        ),
    ] {
        let req = stage_req(pid, edge::StageMethodKind::Token, ck, host, tok);
        let res = svc.stage_credential(req).await.expect("stage succeeds");
        assert!(res.credential_handle.starts_with("ih_"));
    }
    let bad = stage_req(
        "linear",
        edge::StageMethodKind::Token,
        CredentialKind::BotToken,
        Some("api.linear.app"),
        "t",
    );
    assert_eq!(
        svc.stage_credential(bad).await.expect_err("unknown"),
        edge::EdgeError::Refusal(IntegrationRefusalCode::IntegrationProviderUnknown)
    );
}

#[tokio::test]
async fn build_edge_service_registers_github_app_flow_exchanger() {
    let dir = TempDir::new("cl937-appflow");
    let svc = build_edge_service(&make_cfg(&dir.0, None, None, None)).expect("build");
    let gh = stage_req(
        "github",
        edge::StageMethodKind::AppFlowCode,
        CredentialKind::GithubAppInstallation,
        None,
        "../bad",
    );
    assert!(matches!(
        svc.stage_credential(gh).await,
        Err(edge::EdgeError::BadRequest(_))
    ));
    let gt = stage_req(
        "gitea",
        edge::StageMethodKind::AppFlowCode,
        CredentialKind::BotToken,
        Some("git.nalgrove.home.arpa"),
        "ok",
    );
    assert_eq!(
        svc.stage_credential(gt).await.unwrap_err(),
        edge::EdgeError::AppFlowUnsupported
    );
}

#[tokio::test]
async fn build_edge_service_pinned_gitea_validates_pin_and_rejects_other_hosts_and_bad_ca() {
    let dir = TempDir::new("cl937-gitea-tls");
    let fleet_ca = TestCa::new("Fleet Gitea CA");
    let tls = fleet_ca
        .server_tls(&["gitea.fleet.test", "other.fleet.test"])
        .await;
    let (addr, hits) = spawn_mock_gitea(tls, "gt_live").await;
    let pin = edge::PinnedGiteaTarget {
        host: "gitea.fleet.test".into(),
        ip: addr.ip(),
        port: addr.port(),
    };
    let svc = build_edge_service(&make_cfg(
        &dir.0,
        None,
        Some(&fleet_ca.ca_pem),
        Some(pin.clone()),
    ))
    .expect("build");
    let exec = validate_gitea(&svc, "conn-1", "gitea.fleet.test", "gt_live")
        .await
        .expect("ok");
    let edge::EdgeOperationResult::ValidateCredential(acct) = exec.result else {
        panic!("bad op");
    };
    assert_eq!(
        (acct.account_display.as_str(), acct.host.as_str()),
        ("@checklist-bot", "gitea.fleet.test")
    );
    let before = hits.load(Ordering::SeqCst);
    assert!(matches!(
        validate_gitea(&svc, "conn-other", "other.fleet.test", "gt_live").await,
        Err(edge::EdgeError::Source(_))
    ));
    assert!(matches!(
        validate_gitea(&svc, "conn-local", "localhost", "gt_live").await,
        Err(edge::EdgeError::BadRequest(_))
    ));
    assert_eq!(hits.load(Ordering::SeqCst), before);
    let bad_dir = TempDir::new("cl937-bad-ca");
    let wrong_ca = TestCa::new("Other CA");
    let bad_svc = build_edge_service(&make_cfg(
        &bad_dir.0,
        None,
        Some(&wrong_ca.ca_pem),
        Some(pin),
    ))
    .expect("build");
    assert!(matches!(
        validate_gitea(&bad_svc, "conn-2", "gitea.fleet.test", "gt_live").await,
        Err(edge::EdgeError::Source(_))
    ));
}

#[tokio::test]
async fn build_edge_service_unpinned_gitea_blocks_fleet_host_and_rejects_bad_pem() {
    let dir = TempDir::new("cl937-unpinned-ssrf");
    let (pub_ca, fleet_ca) = (TestCa::new("Pub CA"), TestCa::new("Fleet CA"));
    let svc = build_edge_service(&make_cfg(
        &dir.0,
        Some(&pub_ca.ca_pem),
        Some(&fleet_ca.ca_pem),
        None,
    ))
    .expect("build");
    assert!(matches!(
        validate_gitea(&svc, "conn-fleet", "gitea.fleet.test", "gt_tok").await,
        Err(edge::EdgeError::Source(_))
    ));
    assert!(matches!(
        validate_gitea(&svc, "conn-local", "localhost", "gt_tok").await,
        Err(edge::EdgeError::BadRequest(_))
    ));
    let bad_dir = TempDir::new("cl937-bad-pem");
    assert!(build_edge_service(&make_cfg(&bad_dir.0, Some(b"not a pem"), None, None)).is_err());
}
