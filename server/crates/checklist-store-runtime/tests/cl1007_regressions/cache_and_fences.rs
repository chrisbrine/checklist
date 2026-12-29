use super::{Fixture, ISSUER, PROJECT, seed_project};
use checklist_store_activity_service::activity::{
    HealthFacts, HealthLookup, HealthNotes, HealthTarget, Progress, try_observe_activity_health,
};
use checklist_store_core::{Error, Lane};
use checklist_store_project_service::projects::read_ticket;
use checklist_store_review_mutations::review;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use time::{Duration as TimeDuration, OffsetDateTime};

struct FixedFacts {
    target: HealthTarget,
    progress: Progress,
}

impl HealthLookup for FixedFacts {
    async fn facts(&self, _: &mut PgConnection, _: &str, _: &str) -> Result<HealthFacts, Error> {
        Ok(HealthFacts {
            active_attention: true,
            target: Some(self.target.clone()),
            progress: Some(self.progress.clone()),
            session_state: Some("active".into()),
            last_seen: None,
            known_waits: Vec::new(),
            running_jobs: Vec::new(),
        })
    }
}

async fn seed_active_ticket(pool: &PgPool, ticket_id: &str, key: &str, attempt_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,principal,provider,state,authorization_generation)
         VALUES ($1,1,$2,'codex','active',1) ON CONFLICT (id) DO NOTHING",
    )
    .bind(ISSUER)
    .bind(super::ACTOR)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
            created_at,updated_at)
         VALUES ($1,$2,$3,1,'ep-1','st-active','Active test','ready',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(ticket_id)
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,
            phase,state,authorization_generation,started_at,health_progress_at)
         VALUES ($1,$2,1,$3,$4,$5,'implementation','active',1,
            clock_timestamp()-interval '1 hour',clock_timestamp()-interval '1 hour')",
    )
    .bind(PROJECT)
    .bind(attempt_id)
    .bind(ticket_id)
    .bind(ISSUER)
    .bind(super::ACTOR)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id = $3 WHERE project_id = $1 AND id = $2",
    )
    .bind(PROJECT)
    .bind(ticket_id)
    .bind(attempt_id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn work_health_update_without_revision_bump_is_immediately_fresh() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    seed_active_ticket(&fx.pool, "t-health", "CL7-1", "att-health").await;

    let (mut snap, _) = fx.store.primary().begin(Lane::Snapshot).await.unwrap();
    let before = read_ticket(&mut snap, PROJECT, "task_id", "t-health")
        .await
        .unwrap();
    let by_key = read_ticket(&mut snap, PROJECT, "key", "CL7-1")
        .await
        .unwrap();
    snap.commit().await.unwrap();
    assert_eq!(
        (before["revision"].as_i64(), by_key["id"].as_str()),
        (Some(1), Some("t-health"))
    );
    assert!(before["work_health"].is_null());

    let start = OffsetDateTime::now_utc() - TimeDuration::minutes(30);
    let facts = FixedFacts {
        target: HealthTarget {
            kind: "attempt".into(),
            id: "att-health".into(),
            phase: "implementation".into(),
            session_id: ISSUER.into(),
            generation: 1,
        },
        progress: Progress {
            at: start.unix_timestamp(),
            clock: "ticket_attempt".into(),
            token: "cp-1".into(),
        },
    };
    try_observe_activity_health(
        &fx.store.primary(),
        &facts,
        PROJECT,
        "t-health",
        start + TimeDuration::minutes(20),
        HealthNotes::Withheld,
    )
    .await
    .unwrap();

    let (mut snap, _) = fx.store.primary().begin(Lane::Snapshot).await.unwrap();
    let after = read_ticket(&mut snap, PROJECT, "task_id", "t-health")
        .await
        .unwrap();
    snap.commit().await.unwrap();
    assert_eq!(after["revision"], 1);
    assert!(after["work_health"]["observed"].is_i64());
}

async fn seed_reservation_for_review(pool: &PgPool) {
    seed_active_ticket(pool, "t-rev", "CL7-2", "att-rev").await;
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES ('store:s1')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.reservations(project_id,attempt_id,ordinal,scope_kind,permission,
            storage_id,canonical_path,declared_path,path_digest)
         VALUES ($1,'att-rev',0,'file','write','store:s1','/src/a.rs','/src/a.rs',sha256('a'::bytea))",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn batched_project_fences_create_missing_rows_and_lock_in_order() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    seed_project(&fx.pool, "cl1007-p2", "C2").await;
    sqlx::query(
        "INSERT INTO checklist.projects
            (id,revision,name,key_prefix,agent_rule_changes,policy_revision,
             taxonomy_revision,settings_revision,context_revision,closed_days,
             next_ticket_number,next_epic_number,next_triage_number)
         VALUES ('cl1007-p3',1,'cl1007-p3','C3','allowed',1,1,1,1,1,1,1,1)",
    )
    .execute(&fx.pool)
    .await
    .unwrap();

    let (mut tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    checklist_store_core::lock_projects_work(&mut tx, &["cl1007-p3", PROJECT, "cl1007-p2"])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let created: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.project_work_fences WHERE project_id='cl1007-p3')",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(created);
}

#[tokio::test]
async fn non_reservation_review_commands_skip_storage_locks() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    seed_reservation_for_review(&fx.pool).await;

    let mut locker = fx.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM checklist.reservation_storage WHERE id='store:s1' FOR UPDATE")
        .fetch_one(&mut *locker)
        .await
        .unwrap();

    let (mut tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        review::prepare(
            &mut tx,
            PROJECT,
            "task_complete",
            &json!({"task_id": "t-rev"}),
        ),
    )
    .await
    .expect("task_complete must skip reservation_storage locks")
    .unwrap();
    tx.rollback().await.unwrap();

    let (mut tx, _) = fx.store.primary().begin(Lane::Write).await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let blocked = review::prepare(
        &mut tx,
        PROJECT,
        "work_submit",
        &json!({"attempt_id": "att-rev"}),
    )
    .await;
    assert!(blocked.is_err());
    tx.rollback().await.unwrap();
    locker.rollback().await.unwrap();
}
