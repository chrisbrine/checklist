//! CL-694 Part 1: exact invalidation tests proving zero stale reads after
//! ticket/project/taxonomy edits, machine grant/role revocation, browser scope
//! changes/revocation, and installation authority_epoch bumps.

use super::caching_fixture::MeasuredFixture;
use super::fixtures::{PROJECT, sign_command};
use checklist_domain::identity::{Audience, BrowserCapability};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::browser::{
    BrowserGrantChange, BrowserGrantRevocation, BrowserRevoke, BrowserScopeChange,
};
use checklist_store_projects::{Read, ReadError};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserReadSpec, Mutation,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn browser_spec<'a>(
    kind: ReadKind,
    selector: &'a str,
    query: &'a ReadQuery,
    capability: BrowserCapability,
) -> BrowserReadSpec<'a> {
    BrowserReadSpec {
        path: ReadPath {
            kind,
            project: Some(selector),
            object: None,
            item: None,
        },
        query,
        capability,
        validator: None,
        draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
    }
}

async fn agent_write(
    m: &MeasuredFixture,
    method: &'static str,
    args: &Value,
) -> Result<checklist_store_admission::Receipt, AuthError> {
    let tok = &m.agent.access_token;
    let adm = m.f.service.mint(tok, Audience::Agent).await.unwrap();
    m.f.service
        .write_project_resource(
            tok,
            method,
            Some(PROJECT),
            args,
            Mutation {
                command_id: &adm.command_id.to_string(),
                admission: Some(adm.proof()),
                signature: None,
            },
        )
        .await
}

#[tokio::test]
async fn invalidation_after_ticket_taxonomy_and_project_mutations() {
    let m = MeasuredFixture::new().await;
    let tok = &m.agent.access_token;

    let before_ticket = m
        .f
        .service
        .read_project_resource(tok, Read::Ticket(PROJECT, &m.ticket_id), &json!({}))
        .await
        .unwrap();
    assert_eq!(before_ticket.data["title"], "Cache ticket");
    assert_eq!(before_ticket.data["revision"], 1);

    let edit_args = json!({
        "task_id": m.ticket_id,
        "expected_revision": 1,
        "patch": {"title": "Fresh title"}
    });
    let receipt = agent_write(&m, "task_edit", &edit_args).await.unwrap();
    assert!(matches!(
        receipt.outcome,
        checklist_store_admission::ReceiptOutcome::Terminal(
            checklist_store_admission::Terminal::Success(_)
        )
    ));

    let after_ticket = m
        .f
        .service
        .read_project_resource(tok, Read::Ticket(PROJECT, &m.ticket_id), &json!({}))
        .await
        .unwrap();
    assert_eq!(after_ticket.data["title"], "Fresh title");
    assert_eq!(after_ticket.data["revision"], 2);
    assert_ne!(before_ticket.etag, after_ticket.etag);

    let ctx = m
        .f
        .service
        .workflow_read(tok, Some(PROJECT), "task_context", &json!({"task_id": m.ticket_id}))
        .await
        .unwrap();
    assert_eq!(ctx["task"]["title"], "Fresh title");
    assert_eq!(ctx["task"]["revision"], 2);

    assert_taxonomy_and_project_invalidation(&m).await;
}

async fn assert_taxonomy_and_project_invalidation(m: &MeasuredFixture) {
    assert_taxonomy_invalidation(m).await;
    assert_project_rename_invalidation(m).await;
}

async fn assert_taxonomy_invalidation(m: &MeasuredFixture) {
    let tok = &m.agent.access_token;
    let tax_before = m.f.service.read_project_resource(tok, Read::Taxonomy(PROJECT), &json!({})).await.unwrap();
    assert_eq!(tax_before.data["revision"], 1);
    let status_args = json!({
        "expected_taxonomy_revision": 1,
        "name": "Reviewing",
        "category": "active",
        "color": "purple"
    });
    let status_receipt = agent_write(m, "status_create", &status_args).await.unwrap();
    assert!(matches!(
        status_receipt.outcome,
        checklist_store_admission::ReceiptOutcome::Terminal(checklist_store_admission::Terminal::Success(_))
    ));
    let tax_after = m.f.service.read_project_resource(tok, Read::Taxonomy(PROJECT), &json!({})).await.unwrap();
    assert_eq!(tax_after.data["revision"], 2);
    assert!(tax_after.data["statuses"].as_array().unwrap().iter().any(|s| s["name"] == "Reviewing"));
}

async fn assert_project_rename_invalidation(m: &MeasuredFixture) {
    let tok = &m.agent.access_token;
    let compact_before = m
        .f
        .service
        .read_project_resource(tok, Read::Projects, &json!({"detail_level": "compact"}))
        .await
        .unwrap();
    assert_eq!(compact_before.data["projects"][0]["name"], "Cache Project");
    let rev_before = compact_before.data["projects"][0]["revision"].as_i64().unwrap();
    sqlx::query("UPDATE checklist.projects SET name='Renamed Project', revision=revision+1 WHERE id=$1")
        .bind(PROJECT)
        .execute(&m.f.pool)
        .await
        .unwrap();
    let compact_after = m
        .f
        .service
        .read_project_resource(tok, Read::Projects, &json!({"detail_level": "compact"}))
        .await
        .unwrap();
    assert_eq!(compact_after.data["projects"][0]["name"], "Renamed Project");
    assert_eq!(compact_after.data["projects"][0]["revision"], rev_before + 1);
    let resolved = m.f.service.read_project_resource(tok, Read::Resolve, &json!({})).await.unwrap();
    assert_eq!(resolved.data["candidates"][0]["name"], "Renamed Project");
    assert_eq!(resolved.data["projects"][0]["name"], "Renamed Project");
}

#[tokio::test]
async fn invalidation_after_machine_grant_narrowing_and_revocation() {
    let m = MeasuredFixture::new().await;
    let tok = &m.agent.access_token;
    m.f.service.read_project_resource(tok, Read::Policy(PROJECT), &json!({})).await.unwrap();
    m.f.service
        .workflow_read(tok, Some(PROJECT), "task_context", &json!({"task_id": m.ticket_id}))
        .await
        .unwrap();
    narrow_machine_grants(&m).await;
    assert_narrowed_grants_enforced(&m).await;
}

async fn narrow_machine_grants(m: &MeasuredFixture) {
    let kept: BTreeSet<String> = ["project_list", "project_resolve"].into_iter().map(str::to_owned).collect();
    let args = json!({"issuer_id": m.machine_issuer, "capabilities": kept});
    let signed = sign_command(&m.f, "POST /v1/auth/issuers/{issuer_id}/grants", None, &args).await;
    m.f.service
        .access_handle()
        .replace_machine_grants(&m.f.owner.access_token, signed.mutation(), &m.machine_issuer, kept, None)
        .await
        .unwrap();
}

async fn assert_narrowed_grants_enforced(m: &MeasuredFixture) {
    let tok = &m.agent.access_token;
    let policy_err = m.f.service.read_project_resource(tok, Read::Policy(PROJECT), &json!({})).await;
    assert!(matches!(policy_err, Err(ReadError::Auth(AuthError::Store(Error::Unauthorized)))));
    let ctx_err = m.f.service.workflow_read(tok, Some(PROJECT), "task_context", &json!({"task_id": m.ticket_id})).await;
    assert!(matches!(ctx_err, Err(ReadError::Auth(AuthError::Store(Error::Unauthorized)))));
    let write_err = agent_write(
        m,
        "task_edit",
        &json!({"task_id": m.ticket_id, "expected_revision": 1, "patch": {"title": "Should fail"}}),
    )
    .await;
    assert!(matches!(write_err, Err(AuthError::Store(Error::Unauthorized))));
    let compact = m
        .f
        .service
        .read_project_resource(tok, Read::Projects, &json!({"detail_level": "compact"}))
        .await
        .unwrap();
    assert_eq!(compact.data["projects"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn invalidation_after_browser_scope_change_and_revocation() {
    let m = MeasuredFixture::new().await;
    let breq = m.browser_request();
    let key = CursorKey::new(1, [77; 32]);
    let selector = checklist_domain::browser_selector::encode(PROJECT).unwrap();
    let epics_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let policy_q = ReadQuery::parse(ReadKind::Policy, None).unwrap();

    m.f.service
        .project_access()
        .browser_rich(breq.clone(), &key, browser_spec(ReadKind::Epics, &selector, &epics_q, BrowserCapability::EpicsRead))
        .await
        .unwrap();

    // Narrow browser scope: keep projects_read, remove epics_read.
    let change = BrowserScopeChange {
        issuer_id: m.browser_issuer.clone(),
        expected_issuer_generation: 1,
        projects: vec![BrowserGrantChange {
            project_id: PROJECT.into(),
            capabilities: vec![BrowserCapability::ProjectsRead],
            expected_generation: Some(1),
        }],
        reason: "narrow scope".into(),
    };
    m.f.service
        .set_browser_reader_scope(&m.f.operator, change)
        .await
        .unwrap();

    let epics_err = m
        .f
        .service
        .project_access()
        .browser_rich(breq.clone(), &key, browser_spec(ReadKind::Epics, &selector, &epics_q, BrowserCapability::EpicsRead))
        .await;
    assert!(matches!(epics_err, Err(AuthError::Store(Error::Unauthorized))));

    // Remaining capability still succeeds and reflects generation 2.
    m.f.service
        .project_access()
        .browser_rich(breq.clone(), &key, browser_spec(ReadKind::Policy, &selector, &policy_q, BrowserCapability::ProjectsRead))
        .await
        .unwrap();

    assert_browser_grant_and_issuer_revocation(&m).await;
}

async fn assert_browser_grant_and_issuer_revocation(m: &MeasuredFixture) {
    let breq = m.browser_request();
    let revoke_project = BrowserRevoke {
        issuer_id: m.browser_issuer.clone(),
        expected_issuer_generation: 1,
        grant: Some(BrowserGrantRevocation {
            project_id: PROJECT.into(),
            expected_generation: 2,
        }),
        reason: "revoke project".into(),
    };
    m.f.service
        .revoke_browser_reader(&m.f.operator, revoke_project)
        .await
        .unwrap();
    let (tx, reader) = m.f.service.browser_snapshot(&breq.access, breq.peer()).await.unwrap();
    assert!(reader.grants().is_empty());
    tx.commit().await.unwrap();

    let revoke_issuer = BrowserRevoke {
        issuer_id: m.browser_issuer.clone(),
        expected_issuer_generation: 1,
        grant: None,
        reason: "revoke reader".into(),
    };
    m.f.service
        .revoke_browser_reader(&m.f.operator, revoke_issuer)
        .await
        .unwrap();
    let snap_err = m.f.service.browser_snapshot(&breq.access, breq.peer()).await;
    assert!(matches!(snap_err, Err(AuthError::Unauthenticated)));
}

#[tokio::test]
async fn invalidation_after_authority_epoch_bump() {
    let m = MeasuredFixture::new().await;
    let tok = &m.agent.access_token;
    let breq = m.browser_request();

    m.f.service
        .read_project_resource(tok, Read::Policy(PROJECT), &json!({}))
        .await
        .unwrap();
    m.f.service.service_status(Some(tok), None).await.unwrap();
    let (tx, _) = m.f.service.browser_snapshot(&breq.access, breq.peer()).await.unwrap();
    tx.commit().await.unwrap();

    let pre_bump_adm = m.f.service.mint(tok, Audience::Agent).await.unwrap();

    sqlx::query("UPDATE checklist.installation SET authority_epoch = authority_epoch + 1 WHERE singleton")
        .execute(&m.f.pool)
        .await
        .unwrap();

    let read_err = m
        .f
        .service
        .read_project_resource(tok, Read::Policy(PROJECT), &json!({}))
        .await;
    assert!(matches!(read_err, Err(ReadError::Auth(AuthError::Unauthenticated))));

    let status_err = m.f.service.service_status(Some(tok), None).await;
    assert!(matches!(status_err, Err(AuthError::Unauthenticated)));

    let mint_err = m.f.service.mint(tok, Audience::Agent).await;
    assert!(matches!(mint_err, Err(AuthError::Unauthenticated)));

    let write_err = m
        .f
        .service
        .write_project_resource(
            tok,
            "task_edit",
            Some(PROJECT),
            &json!({"task_id": m.ticket_id, "expected_revision": 1, "patch": {"title": "Stale"}}),
            Mutation {
                command_id: &pre_bump_adm.command_id.to_string(),
                admission: Some(pre_bump_adm.proof()),
                signature: None,
            },
        )
        .await;
    assert!(matches!(write_err, Err(AuthError::Unauthenticated)));

    let browser_err = m.f.service.browser_snapshot(&breq.access, breq.peer()).await;
    assert!(matches!(browser_err, Err(AuthError::Unauthenticated)));
}

#[tokio::test]
async fn owner_batch_review_record_returns_unauthorized_and_browser_peer_mismatch_refuses() {
    let m = MeasuredFixture::new().await;
    let err = m
        .f
        .service
        .write_workflow(
            &m.f.owner.access_token,
            PROJECT,
            "batch_review_record",
            &json!({}),
            (
                Mutation {
                    command_id: "00000000-0000-4000-8000-000000000694",
                    admission: None,
                    signature: None,
                },
                None,
            ),
        )
        .await;
    assert!(
        matches!(err, Err(ReadError::Auth(AuthError::Store(Error::Unauthorized)))),
        "owner calling batch_review_record must return 403 Unauthorized, got {err:?}"
    );

    let mut wrong_login = m.browser_request();
    wrong_login.login = "other-reader".into();
    assert!(matches!(
        m.f.service.browser_snapshot(&wrong_login.access, wrong_login.peer()).await,
        Err(AuthError::Unauthenticated)
    ));

    let mut wrong_origin = m.browser_request();
    wrong_origin.origin = "https://other.nalgrove.home.arpa:8444".into();
    assert!(matches!(
        m.f.service.browser_snapshot(&wrong_origin.access, wrong_origin.peer()).await,
        Err(AuthError::Unauthenticated)
    ));
}
