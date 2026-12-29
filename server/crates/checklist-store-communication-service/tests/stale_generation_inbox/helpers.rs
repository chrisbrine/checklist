use checklist_domain::identity::Audience;
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal};
use checklist_store_communication::messages::{carry_generation, carry_pending, pickup};
use checklist_store_communication_service::communication::{
    Author, InboxBudget, InboxPageInput, InboxQuery, InboxSelection, PendingSelection, apply,
    bounded_inbox, pending_notes,
};
use checklist_store_core::{Identity, InitialMode, initialize, migrate};
use checklist_store_identity::CredentialIdentity;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) const PROJECT: &str = "proj-cl1024";
pub(crate) const ORCH: &str = "orch-session";
pub(crate) const WORKER: &str = "worker-session";
pub(crate) const TICKET_DONE: &str = "ticket-done";
pub(crate) const TICKET_ACTIVE: &str = "ticket-active";
pub(crate) const TRIAGE: &str = "triage-1";
const CURSOR_KEY: [u8; 32] = [9_u8; 32];

pub(crate) struct Fixture {
    pub(crate) db: PgPool,
}

impl Fixture {
    pub(crate) async fn new(db: PgPool) -> Self {
        let id = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        migrate(&db, checklist_store_migrations::migrator())
            .await
            .unwrap();
        initialize(&db, id, InitialMode::Writable).await.unwrap();
        sqlx::raw_sql(include_str!("fixture.sql"))
            .execute(&db)
            .await
            .unwrap();
        Self { db }
    }

    pub(crate) async fn run_command(
        &self,
        session: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, (String, Value)> {
        let mut tx = self.db.begin().await.unwrap();
        let work = apply(&mut tx, method, PROJECT, &args, Author::Worker(session))
            .await
            .unwrap();
        match work.outcome {
            CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(body))) => {
                tx.commit().await.unwrap();
                Ok(body)
            }
            CommandOutcome::Complete(Terminal::Failure { code, body }) => {
                tx.rollback().await.unwrap();
                let details = match body {
                    Some(ReceiptBody::Inline(v)) => v,
                    _ => Value::Null,
                };
                Err((code, details))
            }
            _ => panic!("unexpected command outcome"),
        }
    }

    pub(crate) async fn send_ticket_note(&self, task_id: &str, body: &str) -> Value {
        self.run_command(
            WORKER,
            "message_send",
            json!({"task_id": task_id, "body": body}),
        )
        .await
        .unwrap()
    }

    pub(crate) async fn advance_orch_to_gen3(&self) {
        for sql in [
            "UPDATE checklist.issuer_bindings SET generation = 3 WHERE id = $1",
            "UPDATE checklist.sessions SET authorization_generation = 3, revision = revision + 1,
             details = details || jsonb_build_object('reenrolled_at', clock_timestamp(), 'reenrolled_generation', 3)
             WHERE id = $1",
        ] {
            sqlx::query(sql).bind(ORCH).execute(&self.db).await.unwrap();
        }
        for sql in [
            "UPDATE checklist.project_grants SET generation = 3 WHERE project_id = $2 AND issuer_id = $1",
            "UPDATE checklist.session_projects SET generation = 3 WHERE project_id = $2 AND session_id = $1",
            "UPDATE checklist.triage_orchestrations SET revision = revision + 1, authorization_generation = 3
             WHERE project_id = $2 AND session_id = $1 AND ended_at IS NULL",
        ] {
            sqlx::query(sql)
                .bind(ORCH)
                .bind(PROJECT)
                .execute(&self.db)
                .await
                .unwrap();
        }
    }

    pub(crate) async fn resume_orchestration_and_pickup(&self) {
        let mut tx = self.db.begin().await.unwrap();
        sqlx::query(
            "UPDATE checklist.triage_orchestrations
             SET state = 'resumed', ended_at = clock_timestamp(), revision = revision + 1,
                 authorization_generation = 2
             WHERE project_id = $1 AND id = 'orch-gen2'",
        )
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.triage_orchestrations(
                project_id, id, revision, triage_id, session_id, authorization_generation, state, started_at, prior_id, details
             ) VALUES ($1, 'orch-gen3', 1, $2, $3, 3, 'active', clock_timestamp(), 'orch-gen2',
                       '{\"binding_generation\":3,\"resumed_from_orchestration_id\":\"orch-gen2\",\"provider\":\"codex\",\"principal\":\"orch-session\"}'::jsonb)",
        )
        .bind(PROJECT)
        .bind(TRIAGE)
        .bind(ORCH)
        .execute(&mut *tx)
        .await
        .unwrap();
        pickup(&mut tx, PROJECT, None, Some(TRIAGE), ORCH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub(crate) async fn run_carry(
        &self,
        session: &str,
        generation: i64,
    ) -> (Option<String>, usize) {
        let mut tx = self.db.begin().await.unwrap();
        let pending = carry_pending(&mut tx, session, generation, Some(PROJECT))
            .await
            .unwrap();
        let events = carry_generation(&mut tx, session, generation, Some(PROJECT))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (pending, events.len())
    }

    pub(crate) async fn inbox_view(&self, session: &str, generation: i64, args: Value) -> Value {
        let caller = agent_caller(session, generation);
        let query = InboxQuery::from_args(&args).unwrap().unwrap();
        let mut conn = self.db.acquire().await.unwrap();
        let raw = bounded_inbox(
            &mut conn,
            &caller,
            InboxSelection {
                explicit_project: Some(PROJECT),
                eligible_projects: &[PROJECT.into()],
                designated: false,
                native_recovery: Vec::new(),
                carry_deferred: false,
                page: Some(InboxPageInput {
                    project: Some(PROJECT),
                    query,
                    key: &CURSOR_KEY,
                }),
            },
            InboxBudget::default(),
        )
        .await
        .unwrap();
        serde_json::from_str(raw.get()).unwrap()
    }

    pub(crate) async fn pending(&self, session: &str, generation: i64) -> Option<Value> {
        let caller = agent_caller(session, generation);
        let mut conn = self.db.acquire().await.unwrap();
        pending_notes(
            &mut conn,
            &caller,
            PendingSelection {
                explicit_project: Some(PROJECT),
                eligible_projects: &[PROJECT.into()],
                designated: false,
                cursor_key: Some(&CURSOR_KEY),
            },
        )
        .await
        .unwrap()
    }

    pub(crate) async fn delivery_state(&self, delivery_id: &str) -> (String, i64, Option<String>) {
        sqlx::query_as(
            "SELECT state, revision::bigint, details->>'carried_to_delivery_id'
             FROM checklist.deliveries WHERE project_id = $1 AND id = $2",
        )
        .bind(PROJECT)
        .bind(delivery_id)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    pub(crate) async fn seed_stale_attempt(&self) {
        sqlx::query("UPDATE checklist.triage_orchestrations SET state = 'finished', ended_at = clock_timestamp() WHERE project_id = $1")
            .bind(PROJECT).execute(&self.db).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts(project_id, id, revision, task_id, session_id, principal, phase, state, authorization_generation, started_at)
             VALUES ($1, 'attempt-gen2', 1, $2, $3, $3, 'implementation', 'active', 2, clock_timestamp())",
        )
        .bind(PROJECT).bind(TICKET_ACTIVE).bind(ORCH).execute(&self.db).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id = 'attempt-gen2' WHERE project_id = $1 AND id = $2")
            .bind(PROJECT).bind(TICKET_ACTIVE).execute(&self.db).await.unwrap();
    }

    pub(crate) async fn recover_attempt_and_pickup(&self) {
        let mut tx = self.db.begin().await.unwrap();
        sqlx::query("UPDATE checklist.attempts SET state = 'taken_over', ended_at = clock_timestamp() WHERE project_id = $1 AND id = 'attempt-gen2'")
            .bind(PROJECT).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts(project_id, id, revision, task_id, session_id, principal, phase, state, authorization_generation, started_at)
             VALUES ($1, 'attempt-gen3', 1, $2, $3, $3, 'implementation', 'active', 3, clock_timestamp())",
        )
        .bind(PROJECT).bind(TICKET_ACTIVE).bind(ORCH).execute(&mut *tx).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id = 'attempt-gen3' WHERE project_id = $1 AND id = $2")
            .bind(PROJECT).bind(TICKET_ACTIVE).execute(&mut *tx).await.unwrap();
        pickup(&mut tx, PROJECT, Some(TICKET_ACTIVE), None, ORCH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

fn agent_caller(session: &str, generation: i64) -> CredentialIdentity {
    CredentialIdentity {
        audience: Audience::Agent,
        id: session.into(),
        principal: session.into(),
        generation,
        epoch: 1,
    }
}
