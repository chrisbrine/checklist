//! Disposable PostgreSQL 19 database lifecycle and core integration seed helpers (`CL-750`).

use std::sync::Arc;

use checklist_integration_activity::{
    ActivityOutcome, IntegrationActivityService, ProcessItemActivityRequest, compute_content_sha256,
};
use checklist_integration_core::{
    BugStarterFields, CredentialKind, ExternalItem, ExternalVisibility, LinkFilterConfig,
    SetupMethodKind, StartMode, TicketKind, TicketPriority,
};
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_integrations::{
    AtomicIntakeInput, ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage,
    EpicMode, ExternalItemRecord, IntakeOutcome, IntegrationLinkRecord, IntegrationStore,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

use super::sessions::TestSnapshotStore;

const BASE_URL_ENV: &str = "CHECKLIST_STORE_TEST_DATABASE_URL";
pub(crate) const PROJECT_ID: &str = "proj-act";

#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub(crate) struct TicketSnapshot {
    pub(crate) brief: Option<String>,
    pub(crate) acceptance: Option<Value>,
    pub(crate) status_id: Option<String>,
    pub(crate) status_category: Option<String>,
    pub(crate) readiness: Option<String>,
    pub(crate) revision: i64,
    pub(crate) active_attempt_id: Option<String>,
    pub(crate) assigned_session_id: Option<String>,
}

pub(crate) struct ActivityFixture {
    pub(crate) identity: Identity,
    pub(crate) pool: PgPool,
    pub(crate) store: IntegrationStore,
    pub(crate) snapshots: Arc<TestSnapshotStore>,
    pub(crate) service: IntegrationActivityService<TestSnapshotStore>,
    admin_url: String,
    db_name: String,
}

impl ActivityFixture {
    pub(crate) async fn open() -> Self {
        let admin_url = std::env::var(BASE_URL_ENV)
            .expect("set CHECKLIST_STORE_TEST_DATABASE_URL to disposable loopback PG 19");
        let port = parse_loopback_port(&admin_url);
        let db_name = format!("cl750_{}", Uuid::new_v4().simple());
        run_admin_sql(&admin_url, &format!("CREATE DATABASE {db_name}")).await;
        Self::boot(admin_url, &port, db_name).await
    }

    async fn boot(admin_url: String, port: &str, db_name: String) -> Self {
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
        seed_partitions_and_base(&pool, identity).await;

        let primary = Arc::new(Primary::for_verified_primary(pool.clone(), identity));
        let store = IntegrationStore::from_primary(&primary);
        let snapshots = Arc::new(TestSnapshotStore::new(pool.clone()));
        let service = IntegrationActivityService::new(primary, Arc::clone(&snapshots));
        Self {
            identity,
            pool,
            store,
            snapshots,
            service,
            admin_url,
            db_name,
        }
    }

    pub(crate) async fn teardown(self) {
        let Self {
            pool,
            store,
            admin_url,
            db_name,
            ..
        } = self;
        let integration_pool = store.pool().clone();
        integration_pool.close().await;
        pool.close().await;
        run_admin_sql(
            &admin_url,
            &format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"),
        )
        .await;
    }

    pub(crate) async fn seed_link(
        &self,
        provider_id: &str,
        host: &str,
        scope: &str,
        activity_notes_enabled: bool,
    ) -> (String, IntegrationLinkRecord) {
        let conn = self
            .store
            .create_connection(&connection_input(provider_id, host))
            .await
            .unwrap();
        let link = self
            .store
            .create_link(&link_input(
                &conn.id,
                provider_id,
                host,
                scope,
                activity_notes_enabled,
            ))
            .await
            .unwrap();
        (conn.id, link)
    }

    pub(crate) async fn import_with_snapshot(
        &self,
        link: &IntegrationLinkRecord,
        item: &ExternalItem,
    ) -> (String, String, ExternalItemRecord) {
        let input = intake_input(link, self.identity.incarnation, item);
        let outcome = self.store.import_item_atomic(&input).await.unwrap();
        let (task_id, triage_id, mut record) = match outcome {
            IntakeOutcome::Created {
                task_id,
                triage_id,
                item,
                ..
            } => (task_id, triage_id, item),
            other => panic!("expected Created, got {other:?}"),
        };
        let snap_id = self
            .snapshots
            .seed_item_snapshot(PROJECT_ID, &task_id, item)
            .await;
        sqlx::query(
            "UPDATE checklist.external_items SET snapshot_attachment_id = $2 WHERE id = $1",
        )
        .bind(&record.id)
        .bind(&snap_id)
        .execute(&self.pool)
        .await
        .unwrap();
        record.snapshot_attachment_id = Some(snap_id);
        (task_id, triage_id, record)
    }

    pub(crate) async fn ticket_snapshot(&self, task_id: &str) -> TicketSnapshot {
        sqlx::query_as::<_, TicketSnapshot>(
            "SELECT t.brief, t.details->'acceptance' AS acceptance, t.status_id::text,
                    s.category AS status_category, t.readiness, t.revision,
                    t.active_attempt_id::text, t.assigned_session_id::text
             FROM checklist.tickets t
             LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
             WHERE t.project_id = $1 AND t.id = $2",
        )
        .bind(PROJECT_ID)
        .bind(task_id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub(crate) async fn run_item(
        &self,
        provider_display: &str,
        link: &IntegrationLinkRecord,
        record: &ExternalItemRecord,
        fetched: &ExternalItem,
        run_id: &str,
    ) -> ActivityOutcome {
        let req = ProcessItemActivityRequest {
            check_run_id: Some(run_id.to_owned()),
            prior_snapshot: None,
            provider_display_name: provider_display.to_owned(),
            fetched: fetched.clone(),
            record: record.clone(),
            link: link.clone(),
        };
        self.service.process_item(req).await.unwrap()
    }

    pub(crate) async fn message_count(&self, task_id: &str) -> i64 {
        let sql = "SELECT count(*) FROM checklist.messages WHERE task_id = $2 AND project_id = $1";
        sqlx::query_scalar(sql)
            .bind(PROJECT_ID)
            .bind(task_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

pub(crate) fn expect_posted(
    outcome: ActivityOutcome,
) -> checklist_integration_activity::PostedActivityNote {
    match outcome {
        ActivityOutcome::Posted(p) => *p,
        other => panic!("expected Posted, got {other:?}"),
    }
}

fn parse_loopback_port(raw: &str) -> String {
    let stripped = raw
        .trim_start_matches("postgresql://postgres@127.0.0.1:")
        .trim_end_matches("/checklist_2b?sslmode=disable");
    assert!(
        stripped.parse::<u16>().is_ok(),
        "expected loopback checklist_2b URL"
    );
    stripped.to_owned()
}

async fn run_admin_sql(admin_url: &str, sql: &str) {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("admin pg connect");
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&admin)
        .await
        .expect("admin pg exec");
    admin.close().await;
}

async fn seed_partitions_and_base(pool: &PgPool, identity: Identity) {
    let part_sql = "SELECT checklist.maintain_event_partition(
            (date_trunc('month', now() AT TIME ZONE 'UTC') + (m || ' months')::interval)::date,
            true, $1, $2, NULL, NULL
        ) FROM generate_series(0, 1) m";
    sqlx::query(part_sql)
        .bind(identity.server_id)
        .bind(identity.incarnation)
        .execute(pool)
        .await
        .expect("event partition");
    sqlx::raw_sql(include_str!("seed.sql"))
        .execute(pool)
        .await
        .expect("seed base project");
}

fn connection_input(provider_id: &str, host: &str) -> CreateConnectionInput {
    let scopes = vec!["issues:write".to_owned()];
    let secret = CredentialStorage::VaultSecret {
        vault_secret_name: format!("test-{provider_id}-token"),
    };
    CreateConnectionInput {
        created_by: "owner:chris".to_owned(),
        expires_at: None,
        reason_code: None,
        initial_state: ConnectionState::Active,
        permission_summary: "Issues read/write".to_owned(),
        missing_permissions: vec![],
        granted_scopes: scopes,
        credential: secret,
        credential_kind: CredentialKind::VaultReference,
        setup_method: SetupMethodKind::VaultReference,
        account_display: format!("{provider_id}-bot"),
        host: host.to_owned(),
        provider_id: provider_id.to_owned(),
    }
}

fn link_input(
    connection_id: &str,
    provider_id: &str,
    host: &str,
    scope: &str,
    activity_notes_enabled: bool,
) -> CreateLinkInput {
    CreateLinkInput {
        connection_id: connection_id.into(),
        provider_id: provider_id.into(),
        host: host.into(),
        external_scope: scope.into(),
        scope_display: scope.into(),
        visibility: ExternalVisibility::Private,
        project_id: PROJECT_ID.into(),
        epic_mode: EpicMode::CreateOnFirstItem,
        epic_id: None,
        epic_name_template: Some(format!("{provider_id} epic")),
        triage_id: None,
        filters: LinkFilterConfig::default(),
        start_mode: StartMode::AllOpen,
        write_back_config: json!({"close_on_done": true}),
        activity_notes_enabled,
        per_run_cap: 25,
        webhook_secret_ciphertext: None,
        created_by: "owner:chris".into(),
    }
}

fn intake_input(
    link: &IntegrationLinkRecord,
    incarnation: Uuid,
    item: &ExternalItem,
) -> AtomicIntakeInput {
    let digest = compute_content_sha256(item).unwrap();
    AtomicIntakeInput {
        regression_of_resolved: false,
        snapshot_attachment_id: None,
        content_sha256: digest,
        store_incarnation: incarnation,
        link_id: link.id.clone(),
        default_triage_name: format!("{} issues", link.provider_id),
        kind: TicketKind::Bug,
        priority: TicketPriority::Normal,
        starter_fields: BugStarterFields::default(),
        brief: "Original imported ticket brief.".into(),
        title: item.title.clone(),
        external_id: item.external_id.clone(),
        external_key: item.external_key.clone(),
        short_ref: item.short_ref.clone(),
        url: item.url.clone(),
        extra_tag_ids: Vec::new(),
        related_task_ids: Vec::new(),
        observed_at: item.observed_at,
        last_external_updated_at: Some(item.updated_at),
        counts: item.counts.clone(),
        visibility: item.visibility,
        state_label: item.state_label.clone(),
        normalized_state: item.normalized_state,
    }
}
