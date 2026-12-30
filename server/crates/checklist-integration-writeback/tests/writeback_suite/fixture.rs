//! Disposable PostgreSQL 19 test harness for `CL-749` write-back integration tests.

use checklist_integration_core::{
    BugStarterFields, CredentialKind, ExternalVisibility, LinkFilterConfig,
    NormalizedExternalState, ProjectedExternalState, SetupMethodKind, StartMode, TicketKind,
    TicketPriority,
};
use checklist_integration_writeback::{ExternalItemCardView, WriteBackConfig};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::{
    AtomicIntakeInput, ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage,
    EpicMode, IntakeOutcome, IntegrationStore,
};
use checklist_test_pg::IntegrationTempDb;
use sqlx::PgPool;
use time::OffsetDateTime;

pub(crate) struct PgFixture {
    pub(crate) identity: Identity,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    temp_db: IntegrationTempDb,
}

impl PgFixture {
    pub(crate) async fn open() -> Self {
        let _ = tokio::runtime::Handle::current();
        let temp_db = IntegrationTempDb::try_open("wb749", 6, true)
            .await
            .expect("CHECKLIST_STORE_TEST_DATABASE_URL must point to loopback PG 19");
        let identity = temp_db.identity;
        let pool = temp_db.pool.clone();
        let primary = Primary::for_verified_primary(pool.clone(), identity);
        let store = IntegrationStore::from_primary(&primary);
        let fixture = Self {
            identity,
            store,
            pool,
            temp_db,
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
        self.temp_db.teardown().await;
    }
}

pub(crate) fn assert_single_open_github_card(cards: &[ExternalItemCardView]) {
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].host, "github.com");
    assert_eq!(cards[0].item.normalized_state, ProjectedExternalState::Open);
}
