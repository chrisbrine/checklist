use super::storage;
use crate::{auth::Session, journal::Intent, runtime, smoke::PROJECT};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use uuid::Uuid;

fn work(method: &str, args: Value) -> Intent {
    Intent {
        route: method.into(),
        project: Some(PROJECT.into()),
        args,
    }
}

async fn run(session: &Session, intent: Intent, id: Uuid) -> anyhow::Result<Value> {
    let reply = runtime::write(session, intent, id).await?;
    let value = serde_json::from_str(&reply.body.unwrap())?;
    runtime::check_public(&value)?;
    anyhow::ensure!(value["command_id"] == id.to_string() && value["status"] == "succeeded");
    Ok(value)
}

fn claim_request() -> Intent {
    work(
        "work_claim",
        json!({"task_id":"ticket","expected_revision":1,"phase":"implementation"}),
    )
}

#[tokio::test]
async fn private_owner_claim_signed_checkpoint_acknowledge_submit() {
    let session = storage::connected(storage::profile()).await;
    let first = Uuid::new_v4();
    let claim = claim_request();
    let ticket = run(&session, claim.clone(), first).await.unwrap();
    assert_eq!(ticket["result"]["id"], "attempt");
    assert!(ticket["result"].get("claim_token").is_none());
    let checkpoint = work(
        "work_checkpoint",
        json!({"attempt_id":"attempt","progress":"progress"}),
    );
    let check_id = Uuid::new_v4();
    run(&session, checkpoint.clone(), check_id).await.unwrap();
    let policy = work(
        "policy_acknowledge",
        json!({"task_id":"ticket","attempt_id":"attempt","expected_attempt_revision":5,"policy_revision":4,"reason":"reviewed"}),
    );
    run(&session, policy, Uuid::new_v4()).await.unwrap();
    let submit = work(
        "work_submit",
        json!({"task_id":"ticket","attempt_id":"attempt","acceptance_revision":1,"evidence_manifest":{},"acceptance_evidence":[]}),
    );
    run(&session, submit, Uuid::new_v4()).await.unwrap();
    run(&session, checkpoint.clone(), check_id).await.unwrap();
    assert!(
        run(&session, checkpoint.clone(), Uuid::new_v4())
            .await
            .is_err()
    );
    assert_eq!(run(&session, claim, first).await.unwrap(), ticket);
    assert!(
        run(&session, checkpoint.clone(), Uuid::new_v4())
            .await
            .is_err()
    );
    no_private_journal_fields(&session);
}

#[tokio::test]
async fn recovery_replaces_active_credential_and_release_forgets_it() {
    let session = storage::connected(storage::profile()).await;
    let first = Uuid::new_v4();
    let claim = claim_request();
    run(&session, claim, first).await.unwrap();
    let checkpoint = work(
        "work_checkpoint",
        json!({"attempt_id":"attempt","progress":"ok"}),
    );
    let recover = work(
        "work_claim_recover",
        json!({"attempt_id":"attempt","task_id":"ticket","expected_revision":6,"expected_attempt_revision":5,"original_command_id":first}),
    );
    let receipt = run(&session, recover, Uuid::new_v4()).await.unwrap();
    assert!(receipt["result"].get("claim_token").is_none());
    let release = work(
        "work_release",
        json!({"attempt_id":"attempt","reason":"finished"}),
    );
    run(&session, release, Uuid::new_v4()).await.unwrap();
    assert!(run(&session, checkpoint, Uuid::new_v4()).await.is_err());
    no_private_journal_fields(&session);
}

fn no_private_journal_fields(session: &Session) {
    let stored = session
        .state
        .load::<Value>("commands")
        .unwrap()
        .unwrap()
        .to_string();
    assert!(!stored.contains("claim_token"));
    for raw in [b"fixture first".as_slice(), b"fixture rotated"] {
        assert!(!stored.contains(&Digest::hash(raw).to_string()));
    }
}

#[tokio::test]
async fn claim_refuses_page_injection_other_tasks_projects_and_attempts() {
    let session = storage::connected(storage::profile()).await;
    run(
        &session,
        work(
            "work_claim",
            json!({"task_id":"ticket","phase":"implementation","expected_revision":1}),
        ),
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    for (project, args) in [
        (
            PROJECT,
            json!({"attempt_id":"attempt","claim_token":"supplied"}),
        ),
        (PROJECT, json!({"attempt_id":"attempt","task_id":"wrong"})),
        (PROJECT, json!({"attempt_id":"other"})),
        ("foreign", json!({"attempt_id":"attempt"})),
    ] {
        let mut request = work("work_checkpoint", args);
        request.project = Some(project.into());
        assert!(run(&session, request, Uuid::new_v4()).await.is_err());
    }
    assert_eq!(
        session
            .state
            .load::<Value>("commands")
            .unwrap()
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn grant_paths_sign_exact_issuer_and_project_without_adding_them_to_request_body() {
    let session = storage::connected(storage::profile()).await;
    let selector = checklist_wire::browser_selector::encode(PROJECT).unwrap();
    for (route, project, args) in [
        (
            "/v1/auth/issuers/box/grants".to_owned(),
            None,
            json!({"capabilities":["full"],"all_projects":true}),
        ),
        ("/v1/auth/issuers/box/revoke".to_owned(), None, json!({})),
        (
            format!("/v1/auth/project-grants/{selector}/box/revoke"),
            Some(PROJECT.into()),
            json!({}),
        ),
    ] {
        let intent = Intent {
            route,
            project,
            args,
        };
        let value = run(&session, intent, Uuid::new_v4()).await.unwrap();
        assert_eq!(value["result"]["issuer_id"], "box");
    }
}

#[tokio::test]
async fn host_rename_and_workspace_revoke_sign_exact_canonical_payloads() {
    let session = storage::connected(storage::profile()).await;
    let cid = "22222222-2222-4222-8222-222222222222";
    let pid = "33333333-3333-4333-8333-333333333333";
    let root = format!("container-folder:{}", "b".repeat(64));
    let host = json!({"computer_id":cid,"name":"Mac Studio","platform":"macos"});
    let cases = [
        (
            format!("/v1/auth/computers/{cid}/rename"),
            None,
            json!({"name":"Mac Studio"}),
            ("host", host.clone()),
        ),
        (
            "/v1/auth/issuers/box/host".to_owned(),
            None,
            json!({"host":host}),
            ("issuer_id", json!("box")),
        ),
        (
            format!("/v1/auth/container-workspaces/{root}/revoke"),
            None,
            json!({"project_id":pid}),
            ("revoked_grants", json!(1)),
        ),
        (
            format!("/v1/auth/container-workspaces/{root}/revoke"),
            Some(pid.to_owned()),
            json!({"project_id":pid}),
            ("revoked_grants", json!(1)),
        ),
    ];
    for (route, project, args, (field, expected)) in cases {
        let intent = Intent {
            route,
            project,
            args,
        };
        let value = run(&session, intent, Uuid::new_v4()).await.unwrap();
        assert_eq!(value["result"][field], expected);
    }
}

#[tokio::test]
async fn enrollment_and_key_approval_routes_sign_canonical_payloads() {
    let session = storage::connected(storage::profile()).await;
    let pid = "33333333-3333-4333-8333-333333333333";
    let fp = "a".repeat(64);
    let cases = [
        (
            "/v1/auth/owner/enrollments",
            json!({"purpose":"additional_owner","target":{"issuer_id":"owner-2","fingerprint":fp,"purpose":"owner_signing"}}),
            "55555555-5555-4555-8555-555555555555",
        ),
        (
            "/v1/auth/issuers/owner-2/key-approvals",
            json!({"purpose":"owner_key_rotation","target":{"issuer_id":"owner-2","fingerprint":fp,"purpose":"owner_signing","generation":"2"}}),
            "66666666-6666-4666-8666-666666666666",
        ),
        (
            "/v1/auth/machines/enrollments",
            json!({
                "purpose":"machine_enroll",
                "target":{"issuer_id":"mach-1","fingerprint":fp,"purpose":"machine_attestation"},
                "machine":{
                    "providers":["gemini","codex"],
                    "workspaces":[{
                        "id":"ws-1","project_id":pid,"root_ref":"repo","root_fingerprint":fp,
                        "binding_scope":"codex_cli","permission":"write","capabilities":["task_edit","task_create"]
                    }],
                    "host":null,
                    "all_projects":false
                }
            }),
            "77777777-7777-4777-8777-777777777777",
        ),
    ];
    for (route, args, approval_id) in cases {
        let intent = Intent {
            route: route.into(),
            project: None,
            args,
        };
        let value = run(&session, intent, Uuid::new_v4()).await.unwrap();
        assert_eq!(value["result"]["approval_id"], approval_id);
    }
}

#[tokio::test]
async fn malformed_or_mismatched_auth_routes_fail_before_journal_admission() {
    let session = storage::connected(storage::profile()).await;
    let cid = "22222222-2222-4222-8222-222222222222";
    let pid = "33333333-3333-4333-8333-333333333333";
    let other = "44444444-4444-4444-8444-444444444444";
    let fp = "a".repeat(64);
    for (route, project, args) in [
        (
            "/v1/auth/computers/not-a-uuid/rename",
            None,
            json!({"name":"Mac Studio"}),
        ),
        (
            "/v1/auth/issuers/box/host",
            None,
            json!({"issuer_id":"box","host":{"computer_id":cid,"name":"Mac Studio","platform":"macos"}}),
        ),
        (
            "/v1/auth/container-workspaces/root-1/revoke",
            Some(other),
            json!({"project_id":pid}),
        ),
        (
            "/v1/auth/issuers/wrong/key-approvals",
            None,
            json!({"purpose":"owner_key_rotation","target":{"issuer_id":"owner-2","fingerprint":fp,"purpose":"owner_signing","generation":"2"}}),
        ),
        (
            "/v1/auth/owner/enrollments",
            Some(pid),
            json!({"purpose":"additional_owner","target":{"issuer_id":"owner-2","fingerprint":fp,"purpose":"owner_signing"}}),
        ),
        (
            "/v1/auth/machines/enrollments",
            None,
            json!({"purpose":"machine_enroll","target":{"issuer_id":"mach-1","fingerprint":fp,"purpose":"machine_attestation"}}),
        ),
    ] {
        let intent = Intent {
            route: route.into(),
            project: project.map(str::to_owned),
            args,
        };
        assert!(run(&session, intent, Uuid::new_v4()).await.is_err());
    }
    assert!(session.state.load::<Value>("commands").unwrap().is_none());
}
