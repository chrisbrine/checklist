use super::{Scenario, WORK, ok, refused};
use crate::identity_fixture::{
    Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use axum::http::StatusCode;
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use serde_json::{Value, json};

const RECOVER_CLAIM: &str = "work_claim_recover";
const RECOVER_WORK: &str = "work_recover";

#[checklist_test_pg::pg_test]
fn owner_claim_recovery_is_registered_as_a_client_command() {
    assert!(deployment_routes().unwrap().iter().any(|route| {
        route.path == "/v1/commands/work_claim_recover"
            && (route.method, route.access) == ("POST", Access::Client)
    }));
}

#[tokio::test]
async fn same_device_claim_recovery_rotates_and_names_the_new_attempt() {
    let scenario = Scenario::new().await;
    let (claim, original) = claim(&scenario, 1).await;
    let recovery = recovery_input(&claim, &original);
    let result = ok(scenario
        .post(PROJECT, RECOVER_CLAIM, recovery.clone())
        .await);
    assert_eq!(result["id"], claim["id"]);
    assert!(result["claim_token"].is_string() && result["claim_token"] != claim["claim_token"]);
    assert_retained_receipts_have_no_token(&scenario).await;
    refused(
        scenario.post(PROJECT, "work_checkpoint", json!({"task_id":WORK,
            "attempt_id":claim["id"],"claim_token":claim["claim_token"],"progress":"Old credential"})).await,
        "STALE_CLAIM",
    );
    let queued = ok(scenario.post(PROJECT, "work_release", json!({
        "task_id":WORK,"attempt_id":claim["id"],"claim_token":result["claim_token"],"reason":"Release for pickup"
    })).await);
    let (current, _) = self::claim(&scenario, queued["revision"].as_i64().unwrap()).await;
    let (status, stale) = scenario.post(PROJECT, RECOVER_CLAIM, recovery).await;
    assert!(status.is_client_error());
    assert_eq!(stale["error"]["code"], "STALE_CLAIM");
    assert_eq!(
        stale["error"]["details"]["current_attempt_id"],
        current["id"]
    );
}

#[checklist_test_pg::pg_test]
async fn claim_recovery_refuses_a_second_signed_device_and_foreign_project() {
    let mut scenario = Scenario::new().await;
    let (claim, original) = claim(&scenario, 1).await;
    let recovery = recovery_input(&claim, &original);
    let (status, foreign) = scenario
        .post(OTHER_PROJECT, RECOVER_CLAIM, recovery.clone())
        .await;
    assert!(status.is_client_error() && foreign["data"].is_null());

    let second = Key::new();
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let target = second.target("recovery-other-device", KeyPurpose::OwnerSigning);
    let input = json!({"purpose":purpose,"target":target,"machine":null});
    let signed = sign_command(
        &scenario.fixture,
        "POST /v1/auth/owner/enrollments",
        None,
        &input,
    )
    .await;
    let (_, approval) = scenario
        .fixture
        .service
        .approve_enrollment(
            &scenario.fixture.owner.access_token,
            signed.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .unwrap();
    let credential = pair(
        &scenario.fixture.service,
        Audience::Owner,
        &approval.unwrap(),
        &second,
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES($1,$2,1,'[]') ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .bind(&credential.issuer_id)
    .execute(&scenario.fixture.pool)
    .await
    .unwrap();
    scenario.fixture.owner = credential;
    scenario.fixture.owner_key = second;
    refused(
        scenario.post(PROJECT, RECOVER_CLAIM, recovery).await,
        "FORBIDDEN",
    );
}

#[checklist_test_pg::pg_test]
async fn stopped_work_reports_unproved_native_closure_and_retains_the_claim() {
    let scenario = Scenario::new().await;
    let claim = scenario.start_work().await;
    let mut args = closure_input(&claim);
    args["observation_ref"] = json!("caller-asserted-absence");
    let (status, result) = scenario.post(PROJECT, RECOVER_WORK, args).await;
    assert!(status.is_client_error());
    assert_eq!(result["error"]["code"], "NATIVE_CLOSURE_UNPROVEN");
    assert_eq!(
        result["error"]["details"]["missing_capability"],
        "native_conversation_binding"
    );
    assert_eq!(result["error"]["details"]["state"], "unknown");
    let active: Option<String> = sqlx::query_scalar(
        "SELECT active_attempt_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(WORK)
    .fetch_one(&scenario.fixture.pool)
    .await
    .unwrap();
    assert_eq!(active.as_deref(), claim["id"].as_str());
}

#[checklist_test_pg::pg_test]
async fn owner_work_recovery_reads_the_exact_trusted_completed_closure() {
    let scenario = Scenario::new().await;
    let claim = scenario.start_work().await;
    let queued = ok(scenario.post(PROJECT, "work_release", json!({
        "task_id":WORK,"attempt_id":claim["id"],"claim_token":claim["claim_token"],"reason":"Retained fixture"
    })).await);
    record_closure(&scenario, &claim).await;
    let mut args = closure_input(&claim);
    args["expected_revision"] = queued["revision"].clone();
    args["expected_attempt_revision"] = json!(2);
    let qualified = ok(scenario.post(PROJECT, RECOVER_WORK, args.clone()).await);
    assert_eq!(qualified["state"], "released");
    assert_eq!(qualified["observation_ref"], "closed-native");
    args["observation_ref"] = json!("foreign-observation");
    refused(
        scenario.post(PROJECT, RECOVER_WORK, args).await,
        "NATIVE_CLOSURE_UNPROVEN",
    );
}

async fn claim(scenario: &Scenario, revision: i64) -> (Value, Value) {
    let (status, response) = scenario.post(PROJECT, "work_claim", json!({
        "task_id":WORK,"expected_revision":revision,"phase":"implementation","policy_revision":1
    })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(response["command_id"].is_string());
    (response["data"].clone(), response["command_id"].clone())
}

fn recovery_input(claim: &Value, command: &Value) -> Value {
    json!({"task_id":WORK,"expected_revision":claim["task"]["revision"],
        "attempt_id":claim["id"],"expected_attempt_revision":claim["revision"],
        "original_command_id":command})
}

fn closure_input(claim: &Value) -> Value {
    json!({"task_id":WORK,"expected_revision":claim["task"]["revision"],
        "attempt_id":claim["id"],"expected_attempt_revision":claim["revision"],
        "action":"confirm_stopped_revoke","reason":"Check trusted closure evidence"})
}

async fn assert_retained_receipts_have_no_token(scenario: &Scenario) {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.commands WHERE project_id=$1
         AND method IN ('work_claim','work_claim_recover') AND result ? 'claim_token'",
    )
    .bind(PROJECT)
    .fetch_one(&scenario.fixture.pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
}

async fn record_closure(scenario: &Scenario, claim: &Value) {
    let fixture = &scenario.fixture;
    let key = Key::new();
    let machine = fixture
        .enroll_approved_machine(
            "native-closure-fixture",
            &key,
            machine_approval(Permission::Read),
        )
        .await;
    let caller = fixture.agent(&key, &machine, &native_binding()).await;
    let session = &caller.issuer_id;
    let mut db = fixture.pool.begin().await.unwrap();
    let attempt = claim["id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.attempts SET session_id=$3,authorization_generation=1,
         details=details || jsonb_build_object('native_closure_ref','closed-native',
             'installation','fixture-installation','execution_domain','fixture-domain')
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(attempt)
    .bind(session)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(project_id,id,family,revision,parent_id,state,actor,created_at,details)
         VALUES($1,'closed-native','native_closure',1,$2,'released','checklist-native-lifecycle',now(),$3)",
    ).bind(PROJECT).bind(session).bind(json!({
        "observation_ref":"closed-native","old_authorization_generation":1,"installation":"fixture-installation",
        "execution_domain":"fixture-domain","evidence_basis":"process_and_registry","process_state":"gone",
        "registry_state":"absent","released_attempt_ids":[attempt],"pending_attempt_ids":[]
    })).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}
