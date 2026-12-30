//! Automatic roster host metadata through authenticated machine connections.

#[path = "fixture.rs"]
mod fixture;
pub(crate) use checklist_difftest_support::identity as identity_fixture;

use checklist_domain::identity::{MachineHost, MachinePlatform};
use fixture::Fixture;
use identity_fixture::Key;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn refresh_associates_then_renames_without_changing_the_existing_session() {
    let fixture = Fixture::new().await;
    let machine = fixture.machine("automatic-refresh").await;
    let agent = fixture
        .identity
        .agent(&machine.key, &machine.credentials, &machine.binding)
        .await;
    let original = fixture.roster_computers().await;
    let id = Uuid::new_v4();
    assert_ne!(original[0]["computer_id"], json!(id));
    let report = host(id, "Adama");
    let first = fixture
        .refresh(&machine.credentials.refresh_token, &machine.key, &report)
        .await;
    let repeated = fixture
        .refresh(refresh_token(&first), &machine.key, &report)
        .await;
    assert_eq!(fixture.history().await.len(), 1);
    let renamed = fixture
        .refresh(
            refresh_token(&repeated),
            &machine.key,
            &host(id, "Adama Office"),
        )
        .await;
    assert_eq!(renamed["issuer_id"], machine.credentials.issuer_id);
    assert_eq!(
        renamed["issuer_generation"],
        machine.credentials.issuer_generation
    );
    let rows = fixture.history().await;
    assert_eq!(
        rows,
        [
            history(&first, id, true, None, "Adama"),
            history(&first, id, false, Some("Adama"), "Adama Office"),
        ]
    );
    let roster = fixture.roster_computers().await;
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0]["computer_id"], json!(id));
    assert_eq!(roster[0]["name"], "Adama Office");
    assert_eq!(roster[0]["name_source"], "reported");
    assert_eq!(roster[0]["platform"], "macos");
    assert_eq!(roster[0]["agents"][0]["session_id"], agent.issuer_id);
    assert_eq!(roster[0]["agents"], original[0]["agents"]);
}

#[checklist_test_pg::pg_test]
async fn refresh_rejects_unproven_stale_and_conflicting_host_reports() {
    let fixture = Fixture::new().await;
    let machine = fixture.machine("automatic-refusal").await;
    let initial_token = &machine.credentials.refresh_token;
    let stale = fixture.refresh_challenge(initial_token).await;
    let id = Uuid::new_v4();
    let first = fixture
        .refresh(initial_token, &machine.key, &host(id, "Nalgrove"))
        .await;
    let current_token = refresh_token(&first);
    let wrong_key = Key::new();
    let challenge = fixture.refresh_challenge(current_token).await;
    let unproven = fixture
        .finish_refresh(current_token, &wrong_key, challenge, &host(id, "Unproven"))
        .await;
    assert_eq!(unproven.status(), StatusCode::FORBIDDEN);
    let challenge = fixture.refresh_challenge(current_token).await;
    let conflicting = fixture
        .finish_refresh(
            current_token,
            &machine.key,
            challenge,
            &host(Uuid::new_v4(), "Conflicting"),
        )
        .await;
    assert_eq!(conflicting.status(), StatusCode::CONFLICT);
    // The conflict rolls back the credential rotation as well as the metadata.
    let still_current = fixture
        .refresh(current_token, &machine.key, &host(id, "Nalgrove"))
        .await;
    assert_ne!(refresh_token(&still_current), current_token);
    let stale = fixture
        .finish_refresh(initial_token, &machine.key, stale, &host(id, "Stale"))
        .await;
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        fixture.history().await,
        [history(&first, id, true, None, "Nalgrove")]
    );
}

#[checklist_test_pg::pg_test]
async fn broker_enroll_and_refresh_group_independent_issuers_on_nalgrove() {
    let fixture = Fixture::new().await;
    let first = fixture
        .full_machine("synthetic-nalgrove-codex-full", "codex")
        .await;
    let second = fixture
        .full_machine("synthetic-nalgrove-claude-full", "claude")
        .await;
    let id = Uuid::new_v4();
    let mut report = host(id, "Nalgrove");
    report["platform"] = json!("linux");
    let first_agent = fixture
        .identity
        .agent(&first.key, &first.credentials, &first.binding)
        .await;
    let (first_refresh, second_agent) = tokio::join!(
        fixture.refresh(&first.credentials.refresh_token, &first.key, &report),
        fixture.enroll(&second, &report),
    );
    let roster = fixture.roster_computers().await;
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0]["computer_id"], json!(id));
    assert_eq!(roster[0]["name"], "Nalgrove");
    assert_eq!(roster[0]["platform"], "linux");
    let agents = roster[0]["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    assert!(
        agents
            .iter()
            .any(|agent| agent["session_id"] == first_agent.issuer_id
                && agent["provider"] == "codex")
    );
    assert!(
        agents
            .iter()
            .any(|agent| agent["session_id"] == second_agent["issuer_id"]
                && agent["provider"] == "claude")
    );
    assert_ne!(json!(first_agent.issuer_id), second_agent["issuer_id"]);
    let second_issuer = json!({"issuer_id":second.credentials.issuer_id, "issuer_generation":second.credentials.issuer_generation});
    let entries = fixture.history().await;
    assert_eq!(entries.len(), 2);
    let (first_report, second_report) = if entries[0]["issuer_id"] == first_refresh["issuer_id"] {
        (&first_refresh, &second_issuer)
    } else {
        (&second_issuer, &first_refresh)
    };
    assert_eq!(
        entries[0],
        history(first_report, id, true, None, "Nalgrove")
    );
    assert_eq!(
        entries[1],
        history(second_report, id, true, Some("Nalgrove"), "Nalgrove")
    );
}

#[checklist_test_pg::pg_test]
async fn mac_hint_open_associates_only_a_current_machine_credential() {
    let fixture = Fixture::new().await;
    let machine = fixture.machine("automatic-mac-hints").await;
    let agent = fixture
        .identity
        .agent(&machine.key, &machine.credentials, &machine.binding)
        .await;
    let service = &fixture.identity.service;
    let computer_id = Uuid::new_v4();
    let report = MachineHost {
        computer_id,
        name: "Adama".into(),
        platform: MachinePlatform::Macos,
    };
    let denied = service
        .open_delivery_hints(&agent.access_token, Some(&report))
        .await;
    assert!(denied.is_err());
    assert!(fixture.history().await.is_empty());
    let access = &machine.credentials.access_token;
    let (_, page) = service
        .open_delivery_hints(access, Some(&report))
        .await
        .unwrap();
    assert!(page.hints.is_empty());
    service
        .open_delivery_hints(access, Some(&report))
        .await
        .unwrap();
    let issuer = json!({"issuer_id":machine.credentials.issuer_id, "issuer_generation":machine.credentials.issuer_generation});
    assert_eq!(
        fixture.history().await,
        [history(&issuer, computer_id, true, None, "Adama")]
    );
    assert_eq!(
        fixture.roster_computers().await[0]["computer_id"],
        json!(computer_id)
    );
}

#[checklist_test_pg::pg_test]
async fn unchanged_host_report_avoids_physical_host_row_lock_while_conflicts_and_renames_hold() {
    let fixture = Fixture::new().await;
    let machine = fixture.machine("automatic-lockfree-hints").await;
    let _agent = fixture
        .identity
        .agent(&machine.key, &machine.credentials, &machine.binding)
        .await;
    let service = &fixture.identity.service;
    let access = &machine.credentials.access_token;
    let computer_id = Uuid::new_v4();
    let report = MachineHost {
        computer_id,
        name: "Nalgrove".into(),
        platform: MachinePlatform::Linux,
    };
    service
        .open_delivery_hints(access, Some(&report))
        .await
        .unwrap();

    let mut lock_tx = fixture.identity.pool.begin().await.unwrap();
    let locked: Uuid = sqlx::query_scalar(
        "SELECT computer_id FROM checklist.roster_physical_hosts WHERE computer_id=$1 FOR NO KEY UPDATE",
    )
    .bind(computer_id)
    .fetch_one(&mut *lock_tx)
    .await
    .unwrap();
    assert_eq!(locked, computer_id);

    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        service.open_delivery_hints(access, Some(&report)),
    )
    .await
    .expect("unchanged host report must not block on roster_physical_hosts FOR NO KEY UPDATE")
    .unwrap();
    assert_host_conflicts(service, access, &report).await;
    lock_tx.rollback().await.unwrap();

    let renamed = MachineHost {
        name: "Nalgrove Two".into(),
        ..report
    };
    service
        .open_delivery_hints(access, Some(&renamed))
        .await
        .unwrap();
    assert_eq!(fixture.roster_computers().await[0]["name"], "Nalgrove Two");
    assert_eq!(fixture.history().await.len(), 2);
}

async fn assert_host_conflicts(
    service: &checklist_store_runtime::desktop_observations::HintIdentity,
    access: &str,
    report: &MachineHost,
) {
    use checklist_store_core::{AuthError, Error};
    let wrong_platform = MachineHost {
        platform: MachinePlatform::Macos,
        ..report.clone()
    };
    assert!(matches!(
        service
            .open_delivery_hints(access, Some(&wrong_platform))
            .await,
        Err(AuthError::Store(Error::Conflict))
    ));
    let wrong_computer = MachineHost {
        computer_id: Uuid::new_v4(),
        ..report.clone()
    };
    assert!(matches!(
        service
            .open_delivery_hints(access, Some(&wrong_computer))
            .await,
        Err(AuthError::Store(Error::Conflict))
    ));
}

fn host(id: Uuid, name: &str) -> Value {
    json!({"computer_id":id,"name":name,"platform":"macos"})
}

fn history(issuer: &Value, id: Uuid, first: bool, previous: Option<&str>, name: &str) -> Value {
    json!({
        "issuer_id": issuer["issuer_id"],
        "generation": issuer["issuer_generation"],
        "computer_id": id,
        "first_association": first,
        "previous_name": previous,
        "name": name,
    })
}

fn refresh_token(reply: &Value) -> &str {
    reply["refresh_token"].as_str().unwrap()
}
