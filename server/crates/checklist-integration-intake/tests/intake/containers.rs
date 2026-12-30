//! Tests for lazy Epic and per-provider plan Triage creation, restoration, purged replacement,
//! sibling unification, and `CL-780` orchestrated-Triage isolation (§5).

use std::collections::BTreeMap;

use checklist_integration_core::{CredentialKind, FakeItemRecord, FakeSourceConfig, StartMode};
use time::{Duration, OffsetDateTime};

use super::builders::{make_github_item, valid_fake_config};
use super::driver::IntakeLinkRequest;
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn zero_items_creates_no_epic_triage_tag_or_ticket() {
    let fx = IntakeFixture::open().await;
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/empty"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let cfg = valid_fake_config(
        "tok",
        "github.com",
        "acme/empty",
        Vec::new(),
        BTreeMap::new(),
    );
    let service = fx.build_github_service(&conn_id, cfg);

    let rep = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "corr-empty"))
        .await
        .unwrap();
    assert_eq!((rep.new, rep.skipped, rep.carried_over), (0, 0, 0));
    for table in ["tickets", "epics", "triages", "tags"] {
        let count = fx
            .count_table(&format!(
                "SELECT count(*) FROM checklist.{table} WHERE project_id = 'proj-intake'"
            ))
            .await;
        assert_eq!(count, 0, "expected 0 rows in {table} when 0 items arrive");
    }
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn lazy_triage_restored_replaced_and_cl780_orchestrated_bypass_unifies_siblings() {
    let fx = IntakeFixture::open().await;
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_a = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/repo-a"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let link_b = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/repo-b"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let t0 = OffsetDateTime::now_utc() - Duration::hours(3);
    let mut cfg = valid_fake_config(
        "tok",
        "github.com",
        "acme/repo-a",
        vec![item_rec("acme/repo-a", "1", t0 + Duration::minutes(1))],
        BTreeMap::new(),
    );
    cfg.items.insert("acme/repo-b".into(), Vec::new());

    let triage_1 = run_once(&fx, &conn_id, &link_a, cfg.clone()).await;
    assert_eq!(
        fx.store
            .get_link(&link_b)
            .await
            .unwrap()
            .triage_id
            .as_deref(),
        Some(triage_1.as_str())
    );
    verify_archive_restore(&fx, &conn_id, &link_a, &triage_1, &mut cfg, t0).await;
    let triage_3 =
        verify_cl780_bypass(&fx, &conn_id, (&link_a, &link_b), &triage_1, &mut cfg, t0).await;
    verify_purged_replacement(&fx, &conn_id, (&link_a, &link_b), &triage_3, &mut cfg, t0).await;
    fx.teardown().await;
}

async fn verify_archive_restore(
    fx: &IntakeFixture,
    conn_id: &str,
    link_a: &str,
    triage_1: &str,
    cfg: &mut FakeSourceConfig,
    t0: OffsetDateTime,
) {
    sqlx::query(
        "UPDATE checklist.triages SET archived = true WHERE project_id = 'proj-intake' AND id = $1",
    )
    .bind(triage_1)
    .execute(&fx.pool)
    .await
    .unwrap();
    cfg.items.get_mut("acme/repo-a").unwrap().push(item_rec(
        "acme/repo-a",
        "2",
        t0 + Duration::minutes(2),
    ));
    let triage_2 = run_once(fx, conn_id, link_a, cfg.clone()).await;
    assert_eq!(triage_2, triage_1);
    let archived: bool = sqlx::query_scalar(
        "SELECT archived FROM checklist.triages WHERE project_id = 'proj-intake' AND id = $1",
    )
    .bind(triage_1)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(!archived, "archived plan Triage must be restored");
}

async fn verify_cl780_bypass(
    fx: &IntakeFixture,
    conn_id: &str,
    links: (&str, &str),
    triage_1: &str,
    cfg: &mut FakeSourceConfig,
    t0: OffsetDateTime,
) -> String {
    orchestrate_triage(fx, triage_1).await;
    cfg.items.get_mut("acme/repo-a").unwrap().push(item_rec(
        "acme/repo-a",
        "3",
        t0 + Duration::minutes(3),
    ));
    let triage_3 = run_once(fx, conn_id, links.0, cfg.clone()).await;
    assert_ne!(
        triage_3, triage_1,
        "CL-780: must never mutate orchestrated Triage"
    );
    assert_eq!(
        fx.store
            .get_link(links.1)
            .await
            .unwrap()
            .triage_id
            .as_deref(),
        Some(triage_3.as_str())
    );
    let member_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.triage_memberships
         WHERE project_id = 'proj-intake' AND triage_id = $1 AND exited_at IS NULL",
    )
    .bind(triage_1)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(member_count, 2, "orchestrated Triage membership unchanged");
    triage_3
}

async fn verify_purged_replacement(
    fx: &IntakeFixture,
    conn_id: &str,
    links: (&str, &str),
    triage_3: &str,
    cfg: &mut FakeSourceConfig,
    t0: OffsetDateTime,
) {
    sqlx::query(
        "DELETE FROM checklist.triage_memberships WHERE project_id = 'proj-intake' AND triage_id = $1",
    )
    .bind(triage_3)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM checklist.triages WHERE project_id = 'proj-intake' AND id = $1")
        .bind(triage_3)
        .execute(&fx.pool)
        .await
        .unwrap();
    cfg.items.get_mut("acme/repo-b").unwrap().push(item_rec(
        "acme/repo-b",
        "4",
        t0 + Duration::minutes(4),
    ));
    let triage_4 = run_once(fx, conn_id, links.1, cfg.clone()).await;
    assert_ne!(triage_4, triage_3);
    assert_eq!(
        fx.store
            .get_link(links.0)
            .await
            .unwrap()
            .triage_id
            .as_deref(),
        Some(triage_4.as_str())
    );
}

fn item_rec(scope: &str, id: &str, ts: OffsetDateTime) -> FakeItemRecord {
    FakeItemRecord {
        item: make_github_item(scope, id, &format!("Issue {id}"), "Body", ts),
        is_pull_request: false,
        deleted_or_transferred: false,
    }
}

async fn run_once(
    fx: &IntakeFixture,
    conn_id: &str,
    link_id: &str,
    cfg: FakeSourceConfig,
) -> String {
    let service = fx.build_github_service(conn_id, cfg);
    let rep = service
        .intake_link(&IntakeLinkRequest::new(link_id, "corr"))
        .await
        .unwrap();
    assert_eq!(rep.new, 1);
    rep.created[0].triage_id.clone()
}

async fn orchestrate_triage(fx: &IntakeFixture, triage_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.sessions
             (id, revision, principal, provider, authorization_generation, state, details)
         VALUES ('orch-sess', 1, 'agent:orch-sess', 'codex', 1, 'active', '{}'::jsonb)",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
             (project_id, id, triage_id, revision, state, session_id, authorization_generation,
              started_at, ended_at, details)
         VALUES ('proj-intake', 'orch-rec', $1, 1, 'active', 'orch-sess', 1, clock_timestamp(), NULL, '{}'::jsonb)",
    )
    .bind(triage_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}
