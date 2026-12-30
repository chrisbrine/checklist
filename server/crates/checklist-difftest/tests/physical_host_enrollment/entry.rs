pub(crate) use checklist_difftest_support::identity as identity_fixture;

#[path = "mod.rs"]
mod route;

use checklist_domain::identity::{
    Audience, EnrollmentPurpose, KeyPurpose, MachineApproval, MachineHost, MachinePlatform,
    Permission,
};
use checklist_store_identity::pairing::ApprovedEnrollment;
use identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, error_code, machine_approval, pair, pair_finish,
    pair_start, sign_command,
};
use reqwest::StatusCode;
use route::{MACHINE_ENROLLMENT, OwnerRoute};
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn signed_machine_enrollment_groups_host_metadata_only() {
    let fixture = Fixture::new().await;
    let host_id = Uuid::new_v4();
    let approval = machine(
        "worker-a",
        PROJECT,
        Some(host(host_id, MachinePlatform::Macos)),
    );
    let key = Key::new();
    let approved = approve_on_http(&fixture, &key, approval).await;
    assert_eq!(physical_host_count(&fixture).await, 0);
    pair(&fixture.service, Audience::Machine, &approved, &key).await;
    pair_second_and_legacy(&fixture, host_id).await;
    check_enrollment_rows(&fixture, host_id).await;
    reject_platform_mismatch(&fixture, host_id).await;
    check_enrollment_rows(&fixture, host_id).await;
}

async fn approve_on_http(
    fixture: &Fixture,
    key: &Key,
    approval: MachineApproval,
) -> ApprovedEnrollment {
    let route = OwnerRoute::serve(fixture).await;
    let args = json!({
        "purpose": EnrollmentPurpose::MachineEnroll,
        "target": key.target("worker-a", KeyPurpose::MachineAttestation),
        "machine": approval,
    });
    let signed = sign_command(fixture, MACHINE_ENROLLMENT, None, &args).await;
    let different = [
        ("name", json!("Synthetic other name")),
        ("computer_id", json!(Uuid::new_v4())),
        ("platform", json!("linux")),
    ];
    for (field, value) in different {
        let mut altered = args.clone();
        altered["machine"]["host"][field] = value;
        let rejected = route.approve(fixture, &signed, &altered).await;
        assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    }
    let response = route.approve(fixture, &signed, &args).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    ApprovedEnrollment {
        approval_id: serde_json::from_value(body["data"]["approval_id"].clone()).unwrap(),
        code: body["data"]["code"].as_str().unwrap().to_owned(),
    }
}

async fn pair_second_and_legacy(fixture: &Fixture, host_id: Uuid) {
    let mut new_host = host(host_id, MachinePlatform::Macos);
    new_host.name = "Renamed synthetic host".to_owned();
    fixture
        .enroll_approved_machine(
            "worker-b",
            &Key::new(),
            machine("worker-b", OTHER_PROJECT, Some(new_host)),
        )
        .await;
    let legacy = machine("worker-legacy", PROJECT, None);
    assert!(serde_json::to_value(&legacy).unwrap().get("host").is_none());
    fixture
        .enroll_approved_machine("worker-legacy", &Key::new(), legacy)
        .await;
}

async fn reject_platform_mismatch(fixture: &Fixture, host_id: Uuid) {
    let key = Key::new();
    let purpose = EnrollmentPurpose::MachineEnroll;
    let target = key.target("worker-wrong-platform", KeyPurpose::MachineAttestation);
    let machine = machine(
        "worker-wrong-platform",
        PROJECT,
        Some(host(host_id, MachinePlatform::Linux)),
    );
    let args = json!({"purpose":purpose,"target":target,"machine":machine});
    let signed = sign_command(fixture, MACHINE_ENROLLMENT, None, &args).await;
    let approved = fixture
        .service
        .approve_enrollment(
            &fixture.owner.access_token,
            signed.mutation(),
            target,
            Some(machine),
            purpose,
        )
        .await
        .unwrap()
        .1
        .unwrap();
    let mut envelope = fixture
        .service
        .pair_challenge(Audience::Machine, pair_start(&approved, &key))
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    error_code(
        fixture
            .service
            .finish_pair(Audience::Machine, pair_finish(&approved, &key, &envelope))
            .await,
        "CONFLICT",
    );
}

async fn check_enrollment_rows(fixture: &Fixture, host_id: Uuid) {
    let host: (String, String) = sqlx::query_as(
        "SELECT name,platform FROM checklist.roster_physical_hosts WHERE computer_id=$1",
    )
    .bind(host_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(host, ("Renamed synthetic host".into(), "macos".into()));
    assert_eq!(physical_host_count(fixture).await, 1);
    let links: Vec<(String, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT m.issuer_id::text,m.physical_host_id,g.project_id::text
         FROM checklist.identity_machines m
         JOIN checklist.project_grants g ON g.issuer_id=m.issuer_id
         ORDER BY m.issuer_id,g.project_id",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        links,
        [
            ("worker-a".into(), Some(host_id), PROJECT.into()),
            ("worker-b".into(), Some(host_id), OTHER_PROJECT.into()),
            ("worker-legacy".into(), None, PROJECT.into()),
        ]
    );
    let failed_issuer: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.issuer_bindings WHERE id='worker-wrong-platform')",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!failed_issuer);
}

async fn physical_host_count(fixture: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.roster_physical_hosts")
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
}

fn machine(id: &str, project: &str, host: Option<MachineHost>) -> MachineApproval {
    let mut approval = machine_approval(Permission::Write);
    approval.host = host;
    approval.workspaces[0].id = format!("{id}-root");
    approval.workspaces[0].project_id = project.to_owned();
    approval
}

fn host(computer_id: Uuid, platform: MachinePlatform) -> MachineHost {
    MachineHost {
        computer_id,
        name: "Synthetic host".to_owned(),
        platform,
    }
}
