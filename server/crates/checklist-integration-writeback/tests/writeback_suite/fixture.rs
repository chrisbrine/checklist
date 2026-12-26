//! Disposable PostgreSQL 19 test harness for `CL-749` write-back integration tests.

use checklist_integration_core::{
    BugStarterFields, CredentialKind, ExternalVisibility, LinkFilterConfig,
    NormalizedExternalState, ProjectedExternalState, SetupMethodKind, StartMode, TicketKind,
    TicketPriority,
};
use checklist_integration_writeback::{ExternalItemCardView, WriteBackConfig};
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_integrations::{
    AtomicIntakeInput, ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage,
    EpicMode, IntakeOutcome, IntegrationStore,
};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) struct PgFixture {
    pub(crate) identity: Identity,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    admin_dsn: String,
    schema_db: String,
}

impl PgFixture {
    pub(crate) async fn open() -> Self {
        let admin_dsn = std::env::var("CHECKLIST_STORE_TEST_DATABASE_URL")
            .expect("CHECKLIST_STORE_TEST_DATABASE_URL must point to loopback PG 19");
        let port = parse_loopback_port(&admin_dsn);
        let schema_db = format!("wb749_{}", Uuid::new_v4().simple());
        create_disposable_db(&admin_dsn, &schema_db).await;

        let target_dsn =
            format!("postgresql://postgres@127.0.0.1:{port}/{schema_db}?sslmode=disable");
        let pool = PgPoolOptions::new()
            .max_connections(6)
            .connect(&target_dsn)
            .await
            .unwrap();
        let identity = bootstrap_schema(&pool).await;
        let primary = Primary::for_verified_primary(pool.clone(), identity);
        let store = IntegrationStore::from_primary(&primary);
        let fixture = Self {
            identity,
            store,
            pool,
            admin_dsn,
            schema_db,
        };
        fixture
            .insert_project_with_statuses("proj-a", "Alpha", "ALP")
            .await;
        fixture
    }

    async fn insert_project_with_statuses(&self, project_id: &str, title: &str, prefix: &str) {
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
        .bind(project_id)
        .bind(title)
        .bind(prefix)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences VALUES ($1, 0)")
            .bind(project_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1)")
            .bind(project_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses
                 (project_id, id, revision, name, category, sort_order, retired, updated_at)
             SELECT $1, $1 || '-st-' || tag, 1, label, cat, ord, false, clock_timestamp()
             FROM (VALUES
                 ('q', 'Queued', 'queued', 1),
                 ('a', 'In progress', 'active', 2),
                 ('r', 'Review', 'review', 3),
                 ('d', 'Done', 'done', 4),
                 ('c', 'Canceled', 'canceled', 5)
             ) AS s(tag, label, cat, ord)",
        )
        .bind(project_id)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    pub(crate) async fn seed_link(
        &self,
        provider_id: &str,
        host: &str,
        scope: &str,
        config: &WriteBackConfig,
    ) -> (String, String) {
        let conn_in = CreateConnectionInput {
            provider_id: provider_id.into(),
            host: host.into(),
            account_display: format!("{provider_id}-bot"),
            setup_method: SetupMethodKind::Token,
            credential_kind: CredentialKind::FineGrainedPat,
            credential: CredentialStorage::Ciphertext {
                ciphertext: b"ENC-BLOB-749".to_vec(),
                key_version: 1,
            },
            granted_scopes: vec!["issues:write".into()],
            missing_permissions: vec![],
            permission_summary: "Read and update issues".into(),
            initial_state: ConnectionState::Active,
            reason_code: None,
            expires_at: None,
            created_by: "owner:chris".into(),
        };
        let conn = self.store.create_connection(&conn_in).await.unwrap();
        let link_in = CreateLinkInput {
            project_id: "proj-a".into(),
            connection_id: conn.id.clone(),
            provider_id: provider_id.into(),
            host: host.into(),
            external_scope: scope.into(),
            scope_display: scope.into(),
            visibility: ExternalVisibility::Public,
            created_by: "owner:chris".into(),
            epic_mode: EpicMode::CreateOnFirstItem,
            epic_id: None,
            epic_name_template: Some(format!("{provider_id} items")),
            triage_id: None,
            filters: LinkFilterConfig::default(),
            start_mode: StartMode::AllOpen,
            per_run_cap: 25,
            activity_notes_enabled: true,
            write_back_config: serde_json::to_value(config).unwrap(),
            webhook_secret_ciphertext: None,
        };
        let link = self.store.create_link(&link_in).await.unwrap();
        (conn.id, link.id)
    }

    pub(crate) async fn import_item(
        &self,
        link_id: &str,
        external_id: &str,
        external_key: &str,
        url: &str,
    ) -> (String, String) {
        let now = OffsetDateTime::now_utc();
        let input = AtomicIntakeInput {
            link_id: link_id.into(),
            store_incarnation: self.identity.incarnation,
            default_triage_name: "External items".into(),
            external_id: external_id.into(),
            external_key: external_key.into(),
            short_ref: external_key.into(),
            url: url.into(),
            title: format!("Issue {external_key}"),
            brief: "Imported issue details.".into(),
            kind: TicketKind::Bug,
            priority: TicketPriority::High,
            starter_fields: BugStarterFields::default(),
            extra_tag_ids: vec![],
            related_task_ids: vec![],
            normalized_state: NormalizedExternalState::Open,
            state_label: "Open".into(),
            visibility: ExternalVisibility::Public,
            counts: None,
            last_external_updated_at: Some(now),
            observed_at: now,
            content_sha256: [3u8; 32],
            snapshot_attachment_id: None,
            regression_of_resolved: false,
        };
        match self.store.import_item_atomic(&input).await.unwrap() {
            IntakeOutcome::Created { task_id, item, .. } => (task_id, item.id),
            other => panic!("expected Created, got {other:?}"),
        }
    }

    pub(crate) async fn advance_actions_due_now(&self) {
        sqlx::query(
            "UPDATE checklist.integration_actions
             SET due_at = clock_timestamp() - interval '1 second'
             WHERE state = 'pending'",
        )
        .execute(&self.pool)
        .await
        .unwrap();
    }

    pub(crate) async fn teardown(self) {
        self.store.pool().close().await;
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_dsn)
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.schema_db
        )))
        .execute(&admin)
        .await
        .unwrap();
        admin.close().await;
    }
}

fn parse_loopback_port(dsn: &str) -> String {
    dsn.strip_prefix("postgresql://postgres@127.0.0.1:")
        .and_then(|rest| rest.strip_suffix("/checklist_2b?sslmode=disable"))
        .filter(|p| p.parse::<u16>().is_ok())
        .expect("expected loopback checklist_2b URL")
        .to_owned()
}

async fn create_disposable_db(admin_dsn: &str, db_name: &str) {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_dsn)
        .await
        .expect("connect to disposable PG 19");
    let major: i32 =
        sqlx::query_scalar("SELECT current_setting('server_version_num')::int / 10000")
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(major, 19, "PostgreSQL 19 required");
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn bootstrap_schema(pool: &PgPool) -> Identity {
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let migrator = checklist_store_migrations::migrator();
    checklist_store_core::migrate(pool, migrator).await.unwrap();
    checklist_store_core::initialize(pool, identity, InitialMode::Writable)
        .await
        .unwrap();
    sqlx::query(
        "SELECT
             checklist.maintain_event_partition(
                 date_trunc('month', now() AT TIME ZONE 'UTC')::date, true, $1, $2, NULL, NULL
             ),
             checklist.maintain_event_partition(
                 (date_trunc('month', now() AT TIME ZONE 'UTC') + interval '1 month')::date,
                 true, $1, $2, NULL, NULL
             )",
    )
    .bind(identity.server_id)
    .bind(identity.incarnation)
    .execute(pool)
    .await
    .unwrap();
    identity
}

pub(crate) fn assert_single_open_github_card(cards: &[ExternalItemCardView]) {
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].host, "github.com");
    assert_eq!(cards[0].item.normalized_state, ProjectedExternalState::Open);
}
