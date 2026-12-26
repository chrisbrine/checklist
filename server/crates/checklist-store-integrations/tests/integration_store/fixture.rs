//! Disposable PostgreSQL 19 fixture and seed helpers for `CL-744` integration tests.

use checklist_integration_core::{
    BugStarterFields, CredentialKind, ExternalActionKind, ExternalVisibility, LinkFilterConfig,
    NormalizedExternalState, SetupMethodKind, StartMode, TicketKind, TicketPriority,
};
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_events::finish_transaction;
use checklist_store_integrations::{
    ActionTriggerEvent, AtomicIntakeInput, ConnectionState, CreateConnectionInput, CreateLinkInput,
    CredentialStorage, EnqueueActionInput, EpicMode, IntakeOutcome, IntegrationActionRecord,
    IntegrationStore,
};
use checklist_store_projects::{Actor, epics};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

const BASE_URL_ENV: &str = "CHECKLIST_STORE_TEST_DATABASE_URL";

pub(crate) struct PgFixture {
    pub(crate) identity: Identity,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    admin_url: String,
    db_name: String,
}

impl PgFixture {
    pub(crate) async fn open() -> Self {
        let raw = std::env::var(BASE_URL_ENV)
            .expect("set CHECKLIST_STORE_TEST_DATABASE_URL to disposable loopback PG 19");
        let port = raw
            .strip_prefix("postgresql://postgres@127.0.0.1:")
            .and_then(|rest| rest.strip_suffix("/checklist_2b?sslmode=disable"))
            .filter(|p| p.parse::<u16>().is_ok())
            .expect("expected loopback checklist_2b URL")
            .to_owned();
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&raw)
            .await
            .expect("connect to checklist_2b");
        let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(version / 10000, 19, "require PostgreSQL 19");
        let db_name = format!("cl744_{}", Uuid::new_v4().simple());
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        Self::initialize_db(raw, &port, db_name).await
    }

    async fn initialize_db(admin_url: String, port: &str, db_name: String) -> Self {
        let url = format!("postgresql://postgres@127.0.0.1:{port}/{db_name}?sslmode=disable");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .unwrap();
        checklist_store_core::migrate(&pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        checklist_store_core::initialize(&pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        sqlx::query(
            "SELECT checklist.maintain_event_partition(
                 (date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') + make_interval(months => m))::date,
                 true, $1, $2, NULL, NULL
             ) FROM generate_series(0, 1) AS m",
        )
        .bind(identity.server_id)
        .bind(identity.incarnation)
        .execute(&pool)
        .await
        .unwrap();
        let primary = Primary::for_verified_primary(pool.clone(), identity);
        let store = IntegrationStore::from_primary(&primary);
        assert_eq!(
            store.pool().options().get_max_connections(),
            checklist_store_core::postgres::INTEGRATION_POOL_MAX_CONNECTIONS
        );
        let fixture = Self {
            identity,
            store,
            pool,
            admin_url,
            db_name,
        };
        fixture.seed_project("proj-a", "Alpha", "ALP").await;
        fixture.seed_project("proj-b", "Beta", "BET").await;
        fixture
    }

    pub(crate) async fn seed_project(&self, id: &str, name: &str, prefix: &str) {
        sqlx::query(
            "INSERT INTO checklist.projects (
                 id, revision, name, key_prefix, agent_rule_changes, policy_revision,
                 taxonomy_revision, settings_revision, context_revision, closed_days,
                 next_ticket_number, next_epic_number, next_triage_number,
                 created_at, updated_at, details
             ) VALUES (
                 $1, 1, $2, $3, 'allowed', 1, 1, 1, 1, 30, 1, 1, 1,
                 clock_timestamp(), clock_timestamp(), '{}'::jsonb
             )",
        )
        .bind(id)
        .bind(name)
        .bind(prefix)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences VALUES ($1, 0)")
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
        self.seed_statuses(id).await;
    }

    async fn seed_statuses(&self, project_id: &str) {
        for (idx, (suffix, name, category)) in [
            ("q", "Queued", "queued"),
            ("a", "In progress", "active"),
            ("d", "Done", "done"),
            ("c", "Canceled", "canceled"),
        ]
        .into_iter()
        .enumerate()
        {
            sqlx::query(
                "INSERT INTO checklist.statuses
                     (project_id, id, revision, name, category, sort_order, retired, updated_at)
                 VALUES ($1, $2, 1, $3, $4, $5, false, clock_timestamp())",
            )
            .bind(project_id)
            .bind(format!("{project_id}-st-{suffix}"))
            .bind(name)
            .bind(category)
            .bind((idx + 1) as i64)
            .execute(&self.pool)
            .await
            .unwrap();
        }
    }

    pub(crate) async fn seed_epic(&self, project_id: &str, name: &str) -> String {
        let mut tx = self.pool.begin().await.unwrap();
        let actor = owner_actor();
        let mut events = Vec::new();
        let created = epics::write(
            &mut tx,
            project_id,
            "epic_create",
            &json!({ "name": name }),
            &actor,
            &mut events,
        )
        .await
        .unwrap();
        finish_transaction(tx, events, false).await.unwrap();
        created["id"].as_str().unwrap().to_owned()
    }

    pub(crate) async fn seed_github_link(&self, scope: &str) -> (String, String) {
        let conn = self
            .store
            .create_connection(&sample_connection_input("github", "github.com"))
            .await
            .unwrap();
        let link = self
            .store
            .create_link(&sample_link_input(&conn.id, "proj-a", scope, None))
            .await
            .unwrap();
        (conn.id, link.id)
    }

    pub(crate) async fn import_created(&self, link_id: &str, ext_id: &str) -> (String, String) {
        match self
            .store
            .import_item_atomic(&sample_intake_input(
                link_id,
                self.identity.incarnation,
                ext_id,
            ))
            .await
            .unwrap()
        {
            IntakeOutcome::Created { task_id, item, .. } => (task_id, item.id),
            other => panic!("expected Created, got {other:?}"),
        }
    }

    pub(crate) async fn enqueue_done_action(
        &self,
        scope: (&str, &str),
        target: (&str, &str),
        kind: ExternalActionKind,
        marker: &str,
    ) -> IntegrationActionRecord {
        self.store
            .enqueue_action(&EnqueueActionInput {
                project_id: "proj-a".into(),
                task_id: target.0.into(),
                external_item_id: target.1.into(),
                link_id: scope.1.into(),
                connection_id: scope.0.into(),
                trigger_event: ActionTriggerEvent::Done,
                action_kind: kind,
                idempotency_marker: marker.into(),
                comment_body: "Resolved cleanly in Checklist.".into(),
                commit_sha: None,
                max_attempts: 5,
            })
            .await
            .unwrap()
    }

    pub(crate) async fn seed_operation(&self, project_id: Option<&str>, method: &str) -> Uuid {
        let op_id = Uuid::new_v4();
        let cmd_id = Uuid::new_v4().to_string();
        let removal_scope = if project_id.is_some() {
            "project"
        } else {
            "store"
        };
        sqlx::query(
            "INSERT INTO checklist.commands (
                 principal, command_id, project_id, method, digest, incarnation,
                 admitted_at, replay_until, state, receipt_kind, semantic_committed
             ) VALUES (
                 'owner:test', $1, $2, $3, decode(repeat('ab', 32), 'hex'), $4,
                 clock_timestamp(), clock_timestamp() + interval '30 days',
                 'accepted', 'command', false
             )",
        )
        .bind(&cmd_id)
        .bind(project_id)
        .bind(method)
        .bind(self.identity.incarnation)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.operations (
                 id, project_id, principal, command_id, method, intent_digest, incarnation,
                 grant_generation, removal_scope, revision, state, recoverable,
                 created_at, started_at, intent
             ) VALUES (
                 $1, $2, 'owner:test', $3, $4, decode(repeat('ab', 32), 'hex'), $5,
                 1, $6, 1, 'running', false, clock_timestamp(), clock_timestamp(), '{}'::jsonb
             )",
        )
        .bind(op_id)
        .bind(project_id)
        .bind(cmd_id)
        .bind(method)
        .bind(self.identity.incarnation)
        .bind(removal_scope)
        .execute(&self.pool)
        .await
        .unwrap();
        op_id
    }

    pub(crate) async fn teardown(self) {
        self.store.pool().close().await;
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.db_name
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
    }
}

pub(crate) fn owner_actor() -> Actor {
    Actor {
        principal: "owner:chris".into(),
        issuer: "owner:chris".into(),
        generation: 1,
        key_version: 1,
        proof: None,
        command_id: Uuid::new_v4().to_string(),
    }
}

pub(crate) fn sample_connection_input(provider: &str, host: &str) -> CreateConnectionInput {
    CreateConnectionInput {
        provider_id: provider.into(),
        host: host.into(),
        account_display: "acme-bot".into(),
        setup_method: SetupMethodKind::AppFlow,
        credential_kind: CredentialKind::GithubAppInstallation,
        credential: CredentialStorage::Ciphertext {
            ciphertext: b"CIPHERTEXT-ENVELOPE-BLOB-001".to_vec(),
            key_version: 1,
        },
        granted_scopes: vec!["issues:read".into(), "issues:write".into()],
        missing_permissions: Vec::new(),
        permission_summary: "Can read and close issues".into(),
        initial_state: ConnectionState::Active,
        reason_code: None,
        expires_at: None,
        created_by: "owner:chris".into(),
    }
}

pub(crate) fn sample_link_input(
    connection_id: &str,
    project_id: &str,
    scope: &str,
    epic_id: Option<&str>,
) -> CreateLinkInput {
    CreateLinkInput {
        connection_id: connection_id.into(),
        provider_id: "github".into(),
        host: "github.com".into(),
        external_scope: scope.into(),
        scope_display: scope.into(),
        visibility: ExternalVisibility::Private,
        project_id: project_id.into(),
        epic_mode: if epic_id.is_some() {
            EpicMode::Existing
        } else {
            EpicMode::CreateOnFirstItem
        },
        epic_id: epic_id.map(str::to_owned),
        epic_name_template: Some("GitHub Issues".into()),
        triage_id: None,
        filters: LinkFilterConfig::default(),
        start_mode: StartMode::AllOpen,
        write_back_config: json!({"on_done": "comment_and_close"}),
        activity_notes_enabled: true,
        per_run_cap: 25,
        webhook_secret_ciphertext: Some(b"WEBHOOK-CIPHERTEXT-001".to_vec()),
        created_by: "owner:chris".into(),
    }
}

pub(crate) fn sample_intake_input(
    link_id: &str,
    incarnation: Uuid,
    external_id: &str,
) -> AtomicIntakeInput {
    AtomicIntakeInput {
        link_id: link_id.into(),
        store_incarnation: incarnation,
        default_triage_name: "GitHub Issues".into(),
        external_id: external_id.into(),
        external_key: format!("#{external_id}"),
        short_ref: format!("acme/app#{external_id}"),
        url: format!("https://github.com/acme/app/issues/{external_id}"),
        title: format!("External bug {external_id}"),
        brief: "Steps captured from external tracker.".into(),
        kind: TicketKind::Bug,
        priority: TicketPriority::High,
        starter_fields: BugStarterFields {
            reproduction: Some("Run step 1".into()),
            expected: Some("Works".into()),
            actual: Some("Crashes".into()),
            platform: Some("macOS".into()),
            build: Some("1.0".into()),
        },
        extra_tag_ids: Vec::new(),
        related_task_ids: Vec::new(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "open".into(),
        visibility: ExternalVisibility::Private,
        counts: None,
        last_external_updated_at: Some(OffsetDateTime::now_utc()),
        observed_at: OffsetDateTime::now_utc(),
        content_sha256: [7u8; 32],
        snapshot_attachment_id: None,
        regression_of_resolved: false,
    }
}
