use super::*;
use checklist_domain::identity::Audience;
use checklist_store_communication_service::communication::{ReplyGrant, check_delivery_recipient};
use checklist_store_identity_service::assembly::live_actions::{
    live_agent_actions, live_agent_actions_all,
};

#[checklist_test_pg::pg_test]
async fn a_revoked_wildcard_delivery_cannot_reappear_after_reenrollment() {
    let mut case = Case::new("claude", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let note = notes::send(&case, &wildcard, &case.child, &case.root, None).await;
    let old_gap = grant_gap(&case, &wildcard).await;
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(false))
        .await;
    case.reenroll().await;
    // Reproduce the exact collision that a one-step restoration would create.
    let remaining = grant_gap(&case, &wildcard).await + 1 - old_gap;
    assert!((0..=2).contains(&remaining), "{remaining}");
    for _ in 0..remaining {
        case.reenroll().await;
    }
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(true))
        .await;
    case.reenroll().await;
    assert!(grant_gap(&case, &wildcard).await > old_gap);
    let inbox = notes::inbox(&case, &case.root, &format!("/v1/projects/{wildcard}/inbox")).await;
    assert!(
        inbox["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["message_id"] != note.message)
    );
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries
         WHERE project_id=$1 AND message_id=$2 AND recipient_session_id=$3",
    )
    .bind(&wildcard)
    .bind(note.message.as_str().unwrap())
    .bind(&case.root.issuer_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(retained, 1);
}

#[checklist_test_pg::pg_test]
async fn primary_grant_revocation_fences_sibling_and_wildcard_routes() {
    let case = Case::new("claude", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let service = &case.fixture.service;
    let access = &case.machine.access_token;
    let (scope, before) = service.delivery_hint_page(access, None).await.unwrap();
    for project in [OTHER_PROJECT, &wildcard] {
        notes::send(&case, project, &case.child, &case.root, None).await;
        assert_live(&case, project, true).await;
        work::seed_ticket(&case, project, "revocation-work", "queued").await;
    }
    let (_, visible) = service
        .delivery_hint_page(access, Some((&scope, before.checkpoint)))
        .await
        .unwrap();
    assert!(!visible.hints.is_empty());
    let admission = case
        .fixture
        .service
        .mint(&case.root.access_token, Audience::Agent)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND project_id=$2",
    )
    .bind(&case.root.issuer_id)
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (_, hidden) = service
        .delivery_hint_page(access, Some((&scope, before.checkpoint)))
        .await
        .unwrap();
    assert!(hidden.hints.is_empty() && !hidden.more);
    for project in [OTHER_PROJECT, &wildcard] {
        assert_live(&case, project, false).await;
        assert_actions_refused(&case, project, &admission).await;
    }
}

async fn assert_actions_refused(
    case: &Case,
    project: &str,
    admission: &checklist_store_admission::Admission,
) {
    let ticket = "revocation-work";
    let (status, body) = case
        .http
        .get(
            &case.root,
            &format!("/v1/queries/task_context?project_id={project}&task_id={ticket}"),
        )
        .await;
    assert!(status.is_client_error(), "task_context: {body}");
    for (method, args) in [
        (
            "work_claim",
            json!({"project_id":project,"task_id":ticket,"expected_revision":1}),
        ),
        (
            "triage_orchestrate",
            json!({"project_id":project,"action":"start","name":"revocation"}),
        ),
    ] {
        let (status, body) = case
            .http
            .admitted_post(
                &case.root,
                &format!("/v1/commands/{method}"),
                &args,
                admission,
            )
            .await;
        assert!(status.is_client_error(), "{method}: {body}");
    }
    let (_, body) = case.http.command(&case.fixture, &case.child, "message_send",
        &json!({"project_id":project,"body":"rejected recipient","recipient":{"kind":"session","session_id":case.root.issuer_id}})).await;
    assert!(
        !body["data"]["deliveries"]
            .as_array()
            .is_some_and(|deliveries| {
                deliveries.iter().any(|d| {
                    d["recipient_session_id"] == case.root.issuer_id && d["state"] == "queued"
                })
            }),
        "message_send unexpectedly routed: {body}"
    );
}

async fn assert_live(case: &Case, project: &str, allowed: bool) {
    case.assert_object(&case.root, project, allowed).await;
    let mut db = case.fixture.pool.acquire().await.unwrap();
    let generation = case.root.issuer_generation.parse().unwrap();
    let grant = ReplyGrant {
        project_grant_generation: grant_gap(case, project).await + generation,
        designation: None,
    };
    assert_eq!(
        check_delivery_recipient(&mut db, project, &case.root.issuer_id, generation, grant)
            .await
            .unwrap(),
        allowed
    );
    assert_eq!(
        live_agent_actions(&mut db, &case.root.issuer_id, Some(project))
            .await
            .unwrap()
            .is_some(),
        allowed
    );
    if !allowed {
        assert!(
            live_agent_actions_all(&mut db, &case.root.issuer_id)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

async fn grant_gap(case: &Case, project: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT g.generation-s.authorization_generation
         FROM checklist.project_grants g JOIN checklist.sessions s ON s.id=g.issuer_id
         WHERE g.issuer_id=$1 AND g.project_id=$2",
    )
    .bind(&case.root.issuer_id)
    .bind(project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
async fn narrow_subagent_is_not_widened_when_machine_scope_narrows_and_restores() {
    let case = Case::new("claude", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let mut narrow_binding = child_binding(&case.binding, &case.root, "narrow");
    narrow_binding.capabilities = ["task_list".into()].into();
    let narrow = enroll(&case.fixture, &case.machine, &case.key, &narrow_binding).await;

    // Machine-wide narrowing makes workspace capabilities equal the narrow child's attestation.
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["task_list"], None)
        .await;
    // Restoring the machine to full must NOT widen the narrow child's override or project grants.
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], None)
        .await;

    let override_caps: Option<Value> = sqlx::query_scalar(
        "SELECT owner_capabilities FROM checklist.identity_broker_sessions WHERE session_id=$1",
    )
    .bind(&narrow.issuer_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(override_caps, None);
    for project in [PROJECT, OTHER_PROJECT, &wildcard] {
        let caps: Value = sqlx::query_scalar(
            "SELECT capabilities FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2",
        )
        .bind(&narrow.issuer_id)
        .bind(project)
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
        assert_eq!(caps, json!(["task_list"]), "{project}");
        case.assert_object(&narrow, project, false).await;
        case.assert_object(&case.child, project, true).await;
    }
    let (status, body) = case.http.get(&narrow, "/v1/projects").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["projects"],
        json!([]),
        "narrow child must not regain project_list"
    );
    let (status, _) = case
        .http
        .get(&narrow, &format!("/v1/projects/{PROJECT}/tickets"))
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "narrow child keeps attested task_list"
    );
    let (status, _) = case
        .http
        .get(&narrow, &format!("/v1/projects/{PROJECT}/epics"))
        .await;
    assert!(
        status.is_client_error(),
        "narrow child must not regain epic_list"
    );
}

#[checklist_test_pg::pg_test]
async fn cross_project_authorization_locks_target_machine_grant_against_revocation() {
    use checklist_store_identity::CredentialIdentity;
    use checklist_store_identity_service::assembly::authorization::AgentAction;

    let case = Case::new("claude", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let subject = CredentialIdentity {
        id: case.root.issuer_id.clone(),
        principal: case.root.issuer_id.clone(),
        audience: Audience::Agent,
        generation: case.root.issuer_generation.parse().unwrap(),
        epoch: 1,
    };
    let action = AgentAction {
        method: "work_claim",
        capability: "work_claim",
        role: "worker",
        permission: Permission::Write,
    };
    for project in [OTHER_PROJECT, &wildcard] {
        assert_target_machine_grant_locked(&case, &subject, action, project).await;
    }
}

async fn assert_target_machine_grant_locked(
    case: &Case,
    subject: &checklist_store_identity::CredentialIdentity,
    action: checklist_store_identity_service::assembly::authorization::AgentAction,
    project: &str,
) {
    use checklist_store_admission::Scope;
    use checklist_store_identity_service::assembly::authorization::check_agent_project;

    let grant_generation: i64 = sqlx::query_scalar(
        "SELECT generation FROM checklist.project_grants
         WHERE issuer_id=$1 AND project_id=$2 AND revoked_at IS NULL",
    )
    .bind(&case.root.issuer_id)
    .bind(project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    let scope = Scope::Project {
        id: project,
        grant_generation,
    };

    let mut tx = case.fixture.pool.begin().await.unwrap();
    check_agent_project(&mut tx, subject, scope, action)
        .await
        .expect("live cross-project command must authorize");

    let lock_err = sqlx::query(
        "SELECT 1 FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR UPDATE NOWAIT",
    )
    .bind(project)
    .bind(MACHINE_ID)
    .fetch_optional(&case.fixture.pool)
    .await
    .expect_err("target machine grant must be locked FOR SHARE by check_agent_project");
    let code = lock_err
        .as_database_error()
        .and_then(|err| err.code())
        .map(std::borrow::Cow::into_owned);
    assert_eq!(code.as_deref(), Some("55P03"), "{project}: {lock_err}");

    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1, revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
    )
    .bind(project)
    .bind(MACHINE_ID)
    .execute(&case.fixture.pool)
    .await
    .unwrap();

    let mut after = case.fixture.pool.begin().await.unwrap();
    let denied = check_agent_project(&mut after, subject, scope, action).await;
    assert!(
        denied.is_err(),
        "revoked target machine grant must refuse {project}"
    );
}
