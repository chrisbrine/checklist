use super::{board_setup, seed_tickets::SEEDED_NOTE_MARKER};
use crate::identity_fixture::{Fixture, Key, counted_pool};
use checklist_domain::identity::BrokerBinding;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::Credentials;
use checklist_store_runtime::{
    Store,
    identity::{AgentEnroll, IdentityService},
};
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool, postgres::PgConnectOptions};
use std::{env, str::FromStr, sync::Arc};
use uuid::Uuid;

pub(super) const PROJECT_BRIEF_TARGET: usize = 1536;
pub(super) const WORKFLOW_ATTACHMENT_TEXT: &str = "Synthetic submission report artifact for CL-631 baseline.\n\
    Checks executed: synthetic_suite=passed.\n\
    Acceptance 0: verified via synthetic staged artifact.\n\
    Acceptance 1: verified via synthetic staged artifact.\n\
    Acceptance 2: verified via synthetic staged artifact.\n\
    Deterministic body padding for stable baseline serialization size.\n";
pub(super) const WORKFLOW_REVIEW_BODY: &str = "Synthetic independent review evidence report for CL-631 baseline.\n\
    Inspected synthetic staged submission artifact and verified acceptance criteria 0, 1, and 2.\n\
    No defects or blocking findings observed in synthetic benchmark run.\n";
pub(super) const COORD_NOTE_BODY: &str =
    "SYNTHETIC_COORD_MESSAGE_BODY_DO_NOT_LOG check-in for @{Synthetic Worker}.";
pub(super) const WORKER_REPLY_BODY: &str =
    "SYNTHETIC_WORKER_REPLY_BODY_DO_NOT_LOG acknowledged and continuing synthetic work.";

pub(super) fn forbidden_content_markers() -> Vec<&'static str> {
    vec![
        SEEDED_NOTE_MARKER,
        "SYNTHETIC_COORD_MESSAGE_BODY_DO_NOT_LOG",
        "SYNTHETIC_WORKER_REPLY_BODY_DO_NOT_LOG",
        "Synthetic submission report artifact for CL-631",
        "Synthetic independent review evidence report for CL-631",
    ]
}

pub(super) fn test_endpoint() -> Option<PgConnectOptions> {
    let raw = env::var_os("CHECKLIST_TEST_DATABASE_URL")?;
    let dsn = raw.to_str().expect("CHECKLIST_TEST_DATABASE_URL UTF-8");
    let endpoint = PgConnectOptions::from_str(dsn).expect("parse CHECKLIST_TEST_DATABASE_URL");
    assert_eq!(
        endpoint.get_host(),
        "127.0.0.1",
        "use a disposable loopback PostgreSQL instance"
    );
    Some(endpoint)
}

pub(super) struct TemplateBoard {
    pub(super) endpoint: PgConnectOptions,
    pub(super) template_db: String,
    pub(super) identity: Identity,
    pub(super) postgres_version: String,
    pub(super) project_id: String,
    pub(super) epics: [String; 3],
    pub(super) ticket_ids: Vec<String>,
    pub(super) active_triage_id: String,
    pub(super) coord_creds: Credentials,
    pub(super) worker_creds: Credentials,
    pub(super) reviewer_creds: Credentials,
    pub(super) machine_creds: Credentials,
    pub(super) machine_key_pkcs8: Vec<u8>,
    pub(super) worker_binding: BrokerBinding,
    pub(super) scenario_inputs: Value,
}

impl TemplateBoard {
    pub(super) async fn build(endpoint: PgConnectOptions) -> Self {
        let (template_db, postgres_version) =
            board_setup::create_empty_db(&endpoint, "effort_tpl").await;
        let (pool, checkouts) = counted_pool(endpoint.clone().database(&template_db)).await;
        Store::migrate(&pool).await.expect("template migrations");
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .expect("initialize template store");
        let fixture = Fixture::with_owner(pool.clone(), identity, checkouts).await;
        fixture
            .store
            .prepare_event_window()
            .await
            .expect("event window");

        let project_id = board_setup::create_project(&fixture, "Synthetic Platform", "SYN").await;
        let _sibling = board_setup::create_project(&fixture, "Synthetic Sibling", "SIB").await;
        let blocked_status_id = board_setup::normalize_five_statuses(&pool, &project_id).await;
        let enrolled = board_setup::enroll_machine_and_sessions(&fixture, &project_id).await;
        let (brief_bytes, epics, seeded) = board_setup::populate_board(
            (&pool, fixture.store.clone(), identity),
            (&project_id, &blocked_status_id),
            &enrolled,
        )
        .await;
        drop(fixture);
        pool.close().await;
        board_setup::wait_zero_connections(&endpoint, &template_db).await;

        let scenario_inputs = board_setup::build_scenario_inputs(brief_bytes, &seeded);
        Self {
            endpoint,
            template_db,
            identity,
            postgres_version,
            project_id,
            epics,
            ticket_ids: seeded.all_ids,
            active_triage_id: seeded.active_triage_id,
            coord_creds: enrolled.coord,
            worker_creds: enrolled.worker,
            reviewer_creds: enrolled.reviewer,
            machine_creds: enrolled.machine,
            machine_key_pkcs8: enrolled.machine_pkcs8,
            worker_binding: enrolled.worker_binding,
            scenario_inputs,
        }
    }

    pub(super) async fn clone_run_db(&self) -> (String, PgPool, Arc<Store>) {
        let run_db = format!("effort_run_{}", Uuid::new_v4().simple());
        let mut control = PgConnection::connect_with(&self.endpoint)
            .await
            .expect("control PG connect");
        let sql = format!("CREATE DATABASE {run_db} TEMPLATE {}", self.template_db);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut control)
            .await
            .expect("clone template DB");
        let (pool, _) = counted_pool(self.endpoint.clone().database(&run_db)).await;
        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            self.identity,
            AdmissionKey::new(&[53; 32]),
        ));
        (run_db, pool, store)
    }

    pub(super) async fn drop_db(&self, db_name: &str) {
        let mut control = PgConnection::connect_with(&self.endpoint)
            .await
            .expect("control PG connect for drop");
        let sql = format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)");
        let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut control)
            .await;
    }

    pub(super) async fn reenroll_worker(&self, identity_svc: &IdentityService) -> Credentials {
        let key = Key::from_pkcs8(&self.machine_key_pkcs8);
        let challenge = identity_svc
            .agent_challenge(&self.machine_creds.access_token, &self.worker_binding)
            .await
            .expect("worker re-enroll challenge");
        let mut envelope = challenge.envelope;
        envelope.command_id = Uuid::new_v4();
        identity_svc
            .enroll_agent(
                &self.machine_creds.access_token,
                AgentEnroll {
                    challenge_id: envelope.challenge_id,
                    command_id: envelope.command_id,
                    binding: self.worker_binding.clone(),
                    signature: key.sign(&envelope),
                },
            )
            .await
            .expect("worker re-enroll")
    }

    pub(super) async fn cleanup(self) {
        self.drop_db(&self.template_db).await;
    }
}
