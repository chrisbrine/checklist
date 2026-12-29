use self::promotion::stage_cutover;
mod admission_fence;
mod context_notices;
mod events_and_queues;
mod integration_pool;
mod maintenance_pruning;
mod operations;
mod promotion;
mod receipts;
mod regressions;
mod service_backup;
mod service_backup_exhausted;
mod worker_scans;

use crate::admission::{
    Access, Admission, AdmissionKey, Authorize, Caller, Command, CommandDigest, CommandOutcome,
    IssuerKind, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork,
};
use crate::base::{CutoverProof, Error, Identity, InitialMode, Store};
use crate::events::EventDraft;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const BASE_URL: &str = "CHECKLIST_STORE_TEST_DATABASE_URL";
const PROJECT: &str = "test-project";
const ACTOR: &str = "test-principal";
const ISSUER: &str = "test-issuer";
const METHOD: &str = "fixture_apply";
const PROJECT_SCOPE: Scope<'static> = Scope::Project {
    id: PROJECT,
    grant_generation: 1,
};

struct Policy;

impl Authorize for Policy {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        match caller {
            Caller::Issuer { .. } => Ok(()),
            Caller::Setup { .. } => Err(Error::Unauthorized),
        }
    }
}

fn caller(epoch: i64) -> Caller<'static> {
    Caller::Issuer {
        principal: ACTOR,
        id: ISSUER,
        kind: IssuerKind::AgentSession,
        generation: epoch,
        authority_epoch: epoch,
    }
}

fn identity() -> Identity {
    Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    }
}

fn fresh_key() -> [u8; 32] {
    let mut key = [0; 32];
    SystemRandom::new()
        .fill(&mut key)
        .expect("generate fixture key");
    key
}

/// Connect to the dedicated `checklist_2b` database, creating it on first use
/// from the server's default `postgres` database.
async fn admin_pool(raw: &str, port: &str) -> PgPool {
    let options = PgPoolOptions::new().max_connections(1);
    match options.clone().connect(raw).await {
        Ok(pool) => return pool,
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("3D000") => {}
        Err(error) => panic!("connect to checklist_2b: {error}"),
    }
    let default = format!("postgresql://postgres@127.0.0.1:{port}/postgres?sslmode=disable");
    let bootstrap = options.clone().connect(&default).await.unwrap();
    match sqlx::raw_sql("CREATE DATABASE checklist_2b")
        .execute(&bootstrap)
        .await
    {
        Ok(_) => {}
        // A concurrent fixture created it first.
        Err(sqlx::Error::Database(error))
            if matches!(error.code().as_deref(), Some("42P04" | "23505")) => {}
        Err(error) => panic!("create checklist_2b: {error}"),
    }
    bootstrap.close().await;
    options.connect(raw).await.unwrap()
}

struct Fixture {
    store: Store,
    pool: PgPool,
    url: String,
}

impl Fixture {
    async fn open(identity: Identity, key: &[u8; 32], mode: InitialMode) -> Self {
        let raw = std::env::var(BASE_URL).expect("set the disposable loopback PostgreSQL URL");
        let base = raw
            .strip_prefix("postgresql://postgres@127.0.0.1:")
            .and_then(|rest| rest.strip_suffix("/checklist_2b?sslmode=disable"))
            .filter(|port| port.parse::<u16>().is_ok())
            .expect("use the dedicated passwordless checklist_2b loopback test instance");
        let admin = admin_pool(&raw, base).await;
        let server: i32 =
            sqlx::query_scalar("SELECT current_setting('server_version_num')::integer")
                .fetch_one(&admin)
                .await
                .unwrap();
        assert_eq!(server / 10000, 19, "require PostgreSQL major 19");
        // The only SQL interpolation is a UUID rendered as unhyphenated hex.
        let database = format!("cl2b_{}", Uuid::new_v4().simple());
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {database}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        let url = format!("postgresql://postgres@127.0.0.1:{base}/{database}?sslmode=disable");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .unwrap();
        Store::migrate(&pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        Store::migrate(&pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        Store::initialize(&pool, identity, mode).await.unwrap();
        let store = Store::for_verified_primary(pool.clone(), identity, AdmissionKey::new(key));
        store.prepare_event_window().await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE public.fixture_updates (applied bigint NOT NULL);
             INSERT INTO public.fixture_updates VALUES (0);
             INSERT INTO checklist.projects
                (id,revision,name,key_prefix,agent_rule_changes,policy_revision,
                 taxonomy_revision,settings_revision,context_revision,closed_days,
                 next_ticket_number,next_epic_number,next_triage_number)
             VALUES ('test-project',1,'Synthetic 2B','SYN','allowed',1,1,1,1,1,1,1,1);
             INSERT INTO checklist.project_removal_fences VALUES ('test-project',0);
             INSERT INTO checklist.project_work_fences VALUES ('test-project');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let result = Self { store, pool, url };
        result.enroll(1).await;
        result
    }

    async fn ordinary() -> Self {
        Self::open(identity(), &fresh_key(), InitialMode::Writable).await
    }

    async fn enroll(&self, epoch: i64) {
        // Synthetic persisted authority. Credential ceremony belongs to 5A.
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings
                (id,principal,kind,generation,created_at)
             VALUES ($1,$2,'agent_session',$3,clock_timestamp())
             ON CONFLICT (id) DO UPDATE SET generation = EXCLUDED.generation, revoked_at = NULL",
        )
        .bind(ISSUER)
        .bind(ACTOR)
        .bind(epoch)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
             VALUES ($1,$2,$3,'{}'::jsonb)
             ON CONFLICT (project_id,issuer_id) DO UPDATE
             SET generation = EXCLUDED.generation, revoked_at = NULL",
        )
        .bind(PROJECT)
        .bind(ISSUER)
        .bind(epoch)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn applied(&self) -> i64 {
        sqlx::query_scalar("SELECT applied FROM public.fixture_updates")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn stage(&self) -> CutoverProof {
        let proof = CutoverProof {
            source_snapshot: [13; 32],
            source_fence: Uuid::new_v4(),
        };
        stage_cutover(&self.store.primary, proof).await.unwrap();
        proof
    }
}

fn command<'a>(wire_id: &'a str, admission: Option<&'a Admission>, method: &'a str) -> Command<'a> {
    Command {
        caller: caller(1),
        scope: PROJECT_SCOPE,
        method,
        wire_id,
        proof: admission.map(Admission::proof),
        digest: CommandDigest::from_normalized(
            method,
            Some(PROJECT),
            &json!({"edit": "synthetic"}),
        )
        .unwrap(),
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    }
}

async fn apply(db: &mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error> {
    let applied: i64 = sqlx::query_scalar(
        "UPDATE public.fixture_updates SET applied = applied+1 RETURNING applied",
    )
    .fetch_one(db)
    .await?;
    Ok(TransactionWork::new(CommandOutcome::Complete(
        Terminal::Success(ReceiptBody::Inline(json!({"applied": applied}))),
    )))
}

async fn queue(_: &mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error> {
    Ok(TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({"fake":"intent"})),
    }))
}

fn operation(receipt: Receipt) -> crate::admission::Operation {
    match receipt.outcome {
        ReceiptOutcome::Operation(operation) => operation,
        other => panic!("expected operation, got {other:?}"),
    }
}

fn error<T>(result: Result<T, Error>, expected: &str) {
    let actual = result.err().expect("expected refusal");
    assert_eq!(actual.code(), expected, "unexpected error {actual:?}");
}

fn event(id: Uuid, value: Value) -> EventDraft {
    EventDraft {
        id,
        project_id: Some(PROJECT.into()),
        entity_id: Some("synthetic-entity".into()),
        actor: ACTOR.into(),
        kind: "fixture_changed".into(),
        entity_kind: Some("fixture".into()),
        entity_revision: Some(2),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: value,
    }
}
