use super::*;
use crate::projects::{self, Actor, context_notes};

const SAVE: &str = "project_settings_save";

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn context_notices_commit_once_and_resume_after_batch_rollback() {
    let fixture = setup().await;
    save(
        &fixture,
        json!({"expected_revision":1,"brief":"Synthetic brief"}),
    )
    .await;
    assert_state(&fixture, 0, "pending", 1).await;
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 32, "pending", 2).await;
    let saved: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE author_session_id=$1
         AND author_kind='worker' AND pickup_pending) FROM checklist.messages",
    )
    .bind(ISSUER)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(saved, (32, 32));
    sqlx::raw_sql(
        "ALTER TABLE checklist.messages ADD CONSTRAINT fixture_notice_rollback
                  CHECK (task_id <> 'notice-ticket-34')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert!(turn(&fixture).await.is_err());
    assert_state(&fixture, 32, "pending", 2).await;
    sqlx::raw_sql("ALTER TABLE checklist.messages DROP CONSTRAINT fixture_notice_rollback")
        .execute(&fixture.pool)
        .await
        .unwrap();
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 64, "pending", 3).await;
    assign_later_recipient(&fixture).await;
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 69, "complete", 4).await;
    let recipient: (String, String) = sqlx::query_as(
        "SELECT d.recipient_session_id::text,d.state FROM checklist.deliveries d
         JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
         WHERE m.task_id='notice-ticket-70'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(recipient, ("notice-recipient".into(), "queued".into()));
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 69, "complete", 4).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn context_notices_retire_remaining_work_after_author_grant_changes() {
    let fixture = setup().await;
    save(
        &fixture,
        json!({"expected_revision":1,"brief":"Synthetic brief"}),
    )
    .await;
    turn(&fixture).await.unwrap();
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(ISSUER)
    .execute(&fixture.pool)
    .await
    .unwrap();
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 32, "revoked", 3).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn context_notices_pin_only_changes_skip_inapplicable_and_new_tickets() {
    let fixture = setup().await;
    save(&fixture, json!({"expected_revision":1,"pinned_decisions":[{"body":"Synthetic pin","task_kinds":["bug"]}]})).await;
    sqlx::raw_sql(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
         VALUES('test-project','late-ticket','SYN-71',1,'epic-1','active','Late synthetic ticket','bug','ready')",
    ).execute(&fixture.pool).await.unwrap();
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 0, "pending", 2).await;
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 0, "pending", 3).await;
    turn(&fixture).await.unwrap();
    assert_state(&fixture, 1, "complete", 4).await;
    let ticket: String = sqlx::query_scalar("SELECT task_id::text FROM checklist.messages")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(ticket, "notice-ticket-70");
}

async fn assign_later_recipient(fixture: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
         VALUES ('test-project','notice-attempt',1,'notice-ticket-70','notice-recipient','notice-peer',
                 'implementation','active',1);
         UPDATE checklist.tickets SET active_attempt_id='notice-attempt'
         WHERE project_id='test-project' AND id='notice-ticket-70';",
    ).execute(&fixture.pool).await.unwrap();
}

async fn save(fixture: &Fixture, args: Value) {
    let store = &fixture.store;
    let issued = store.mint_command(caller(1), &Policy).await.unwrap();
    let command_id = issued.command_id.to_string();
    let mut intent = command(&command_id, Some(&issued), SAVE);
    intent.digest = CommandDigest::from_normalized(SAVE, Some(PROJECT), &args).unwrap();
    let receipt = store
        .submit(&intent, &Policy, async |db| {
            projects::lock_project_work(db, PROJECT).await?;
            let actor = Actor {
                issuer: ISSUER.into(),
                principal: ACTOR.into(),
                generation: 1,
                key_version: 1,
                proof: None,
                command_id: command_id.clone(),
            };
            let work = projects::execute(db, SAVE, Some(PROJECT), &args, &actor).await?;
            assert!(
                matches!(work.outcome, Terminal::Success(_)),
                "{:?}",
                work.outcome
            );
            Ok(TransactionWork {
                outcome: CommandOutcome::Complete(work.outcome),
                events: work.events,
                wake_jobs: work.wake_jobs,
                protected_refcount: work.protected_refcount,
            })
        })
        .await
        .unwrap();
    let retry = store
        .submit(&intent, &Policy, async |_| {
            panic!("replayed the context edit")
        })
        .await
        .unwrap();
    assert_eq!(receipt, retry);
    let version: (i64, i64) = sqlx::query_as(
        "SELECT revision::bigint,context_revision::bigint FROM checklist.projects WHERE id=$1",
    )
    .bind(PROJECT)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(version, (2, 2));
}

async fn turn(fixture: &Fixture) -> Result<bool, Error> {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()
                 WHERE kind='project_context_notice' AND state='ready'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    context_notes::turn(&fixture.store, Uuid::new_v4()).await
}

async fn assert_state(fixture: &Fixture, count: i64, state: &str, revision: i64) {
    let observed: (i64, i64, String, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.messages),
                (SELECT count(DISTINCT task_id) FROM checklist.messages),
                state,revision::bigint FROM checklist.internal_receipts WHERE family='project_context_notice'",
    ).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(observed, (count, count, state.into(), revision));
}

async fn setup() -> Fixture {
    let fixture = Fixture::ordinary().await;
    sqlx::raw_sql(include_str!("context_notices.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    fixture
}
