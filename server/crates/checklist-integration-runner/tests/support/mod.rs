//! Shared disposable PostgreSQL 19 + loopback `EdgeService` harness for `CL-747` tests.

mod bootstrap;
pub(crate) mod probes;
pub(crate) mod sources;

use std::net::SocketAddr;
use std::sync::Arc;

use axum_server::Handle;
use checklist_integration_core::{
    CredentialKind, ExternalVisibility, IntegrationProviderRegistry, LinkFilterConfig,
    SetupMethodKind, StartMode,
};
use checklist_integration_edge::{
    ConsumeHandleRequest, IntegrationEdgeClient, StageCredentialRequest, StageMethodKind,
    decode_ciphertext_b64,
};
use checklist_integration_runner::{IntegrationCheckRunner, LinkItemProcessor};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::{
    ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage,
    EditConnectionInput, EpicMode, IntegrationStore,
};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

use sources::{TEST_HOST, TEST_PROVIDER};

pub(crate) struct TestHarness {
    pub(crate) identity: Identity,
    pub(crate) primary: Arc<Primary>,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    pub(crate) edge_client: IntegrationEdgeClient,
    edge_handle: Handle<SocketAddr>,
    admin_url: String,
    db_name: String,
}

impl TestHarness {
    pub(crate) async fn start(registry: Arc<IntegrationProviderRegistry>) -> Self {
        let admin_url = bootstrap::resolve_pg_url();
        let (port, db_name) = bootstrap::create_temp_db(&admin_url).await;
        let db_url = format!("postgresql://postgres@127.0.0.1:{port}/{db_name}?sslmode=disable");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&db_url)
            .await
            .expect("connect runner test db");
        let identity = bootstrap::bootstrap_schema(&pool).await;
        let primary = Arc::new(Primary::for_verified_primary(pool.clone(), identity));
        let store = IntegrationStore::from_primary(&primary);
        let (edge_client, edge_handle) = bootstrap::spawn_loopback_edge(identity, registry).await;
        let harness = Self {
            identity,
            primary,
            store,
            pool,
            edge_client,
            edge_handle,
            admin_url,
            db_name,
        };
        harness.insert_project("proj-alpha", "Alpha", "ALP").await;
        harness.insert_project("proj-beta", "Beta", "BET").await;
        harness
    }

    async fn insert_project(&self, id: &str, name: &str, prefix: &str) {
        let sql = "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,\
                   policy_revision,taxonomy_revision,settings_revision,context_revision,\
                   closed_days,next_ticket_number,next_epic_number,next_triage_number,\
                   created_at,updated_at,details) VALUES($1,1,$2,$3,'allowed',1,1,1,1,30,1,1,1,\
                   clock_timestamp(),clock_timestamp(),'{}'::jsonb)";
        sqlx::query(sql)
            .bind(id)
            .bind(name)
            .bind(prefix)
            .execute(&self.pool)
            .await
            .expect("insert project");
        sqlx::query("INSERT INTO checklist.project_removal_fences VALUES($1, 0)")
            .bind(id)
            .execute(&self.pool)
            .await
            .expect("insert removal fence");
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
            .bind(id)
            .execute(&self.pool)
            .await
            .expect("insert project work fence");
        bootstrap::insert_default_statuses(&self.pool, id).await;
    }

    /// Stage and encrypt `raw_token` through the real loopback `EdgeService`, then
    /// persist the encrypted ciphertext in `checklist.integration_connections`.
    pub(crate) async fn create_encrypted_connection(
        &self,
        raw_token: &str,
        display: &str,
    ) -> String {
        let staged = self
            .edge_client
            .stage_credential(&StageCredentialRequest {
                correlation_id: format!("stage-{}", Uuid::new_v4()),
                caller_principal: "owner:test".into(),
                provider_id: TEST_PROVIDER.into(),
                method_kind: StageMethodKind::Token,
                credential_kind: CredentialKind::FineGrainedPat,
                secret_payload: raw_token.into(),
                host: Some(TEST_HOST.into()),
                account_hint: Some(display.into()),
                expires_at: None,
                saved_oauth_client_id: None,
                saved_oauth_ciphertext: None,
            })
            .await
            .expect("stage credential");
        let conn = self.insert_placeholder_connection(display).await;
        let consumed = self
            .edge_client
            .consume_handle(&ConsumeHandleRequest {
                correlation_id: format!("consume-{}", Uuid::new_v4()),
                caller_principal: "owner:test".into(),
                provider_id: TEST_PROVIDER.into(),
                connection_id: conn.id.clone(),
                credential_handle: staged.credential_handle,
            })
            .await
            .expect("consume handle");
        let ciphertext =
            decode_ciphertext_b64(&consumed.credential_ciphertext_b64).expect("decode ciphertext");
        self.store
            .edit_connection(&EditConnectionInput {
                id: conn.id.clone(),
                expected_revision: conn.revision,
                account_display: None,
                credential: Some((
                    consumed.credential_kind,
                    CredentialStorage::Ciphertext {
                        ciphertext,
                        key_version: consumed.credential_key_version,
                    },
                )),
                granted_scopes: None,
                missing_permissions: None,
                permission_summary: None,
                expires_at: None,
                last_checked_at: None,
            })
            .await
            .expect("rotate to encrypted ciphertext");
        conn.id
    }

    async fn insert_placeholder_connection(
        &self,
        display: &str,
    ) -> checklist_store_integrations::ConnectionRecord {
        self.store
            .create_connection(&CreateConnectionInput {
                provider_id: TEST_PROVIDER.into(),
                host: TEST_HOST.into(),
                account_display: display.into(),
                setup_method: SetupMethodKind::Token,
                credential_kind: CredentialKind::FineGrainedPat,
                credential: CredentialStorage::VaultSecret {
                    vault_secret_name: "placeholder-replaced-immediately".into(),
                },
                granted_scopes: vec!["issues:write".into()],
                missing_permissions: Vec::new(),
                permission_summary: "Issues read/write".into(),
                initial_state: ConnectionState::Active,
                reason_code: None,
                expires_at: None,
                created_by: "owner:test".into(),
            })
            .await
            .expect("create placeholder conn")
    }

    pub(crate) async fn create_link(
        &self,
        connection_id: &str,
        project_id: &str,
        scope: &str,
        per_run_cap: i32,
    ) -> String {
        self.store
            .create_link(&CreateLinkInput {
                connection_id: connection_id.into(),
                provider_id: TEST_PROVIDER.into(),
                host: TEST_HOST.into(),
                external_scope: scope.into(),
                scope_display: scope.into(),
                visibility: ExternalVisibility::Private,
                project_id: project_id.into(),
                epic_mode: EpicMode::CreateOnFirstItem,
                epic_id: None,
                epic_name_template: Some("Imported".into()),
                triage_id: None,
                filters: LinkFilterConfig::default(),
                start_mode: StartMode::AllOpen,
                per_run_cap,
                activity_notes_enabled: true,
                write_back_config: json!({"close_on_done": true}),
                webhook_secret_ciphertext: None,
                created_by: "owner:test".into(),
            })
            .await
            .expect("create link")
            .id
    }

    pub(crate) async fn insert_observer_operation(
        &self,
        principal: &str,
        project_id: Option<&str>,
    ) -> Uuid {
        let op_id = Uuid::new_v4();
        let cmd_id = Uuid::new_v4().to_string();
        let scope = if project_id.is_some() {
            "project"
        } else {
            "store"
        };
        sqlx::query(
            "INSERT INTO checklist.commands (
                 principal, command_id, project_id, method, digest, incarnation,
                 admitted_at, replay_until, state, receipt_kind, semantic_committed
             ) VALUES (
                 $1, $2, $3, 'integration_check_start', decode(repeat('cd', 32), 'hex'), $4,
                 clock_timestamp(), clock_timestamp() + interval '30 days',
                 'accepted', 'command', false
             )",
        )
        .bind(principal)
        .bind(&cmd_id)
        .bind(project_id)
        .bind(self.identity.incarnation)
        .execute(&self.pool)
        .await
        .expect("insert command");
        sqlx::query(
            "INSERT INTO checklist.operations (
                 id, project_id, principal, command_id, method, intent_digest, incarnation,
                 grant_generation, removal_scope, revision, state, recoverable,
                 created_at, started_at, intent
             ) VALUES (
                 $1, $2, $3, $4, 'integration_check_start', decode(repeat('cd', 32), 'hex'), $5,
                 1, $6, 1, 'queued', false, clock_timestamp(), NULL, '{}'::jsonb
             )",
        )
        .bind(op_id)
        .bind(project_id)
        .bind(principal)
        .bind(&cmd_id)
        .bind(self.identity.incarnation)
        .bind(scope)
        .execute(&self.pool)
        .await
        .expect("insert operation");
        op_id
    }

    pub(crate) async fn admit_owner_global_check(
        &self,
    ) -> checklist_integration_runner::CheckStartAccepted {
        let op_id = self.insert_observer_operation("owner:chris", None).await;
        checklist_integration_runner::start_or_join_check(
            &self.store,
            &checklist_integration_runner::CheckStartRequest {
                scope: checklist_integration_runner::CheckScope::Global,
                trigger: checklist_store_integrations::CheckRunTrigger::Owner,
                triggered_by: "owner:chris".into(),
                observer_operation_id: Some(op_id),
            },
        )
        .await
        .expect("start owner global check")
    }

    pub(crate) fn open_runner(
        &self,
        processor: Arc<dyn LinkItemProcessor>,
    ) -> IntegrationCheckRunner {
        IntegrationCheckRunner::new(
            self.store.clone(),
            Arc::new(self.edge_client.clone()),
            Arc::new(probes::ToggleAdmissionGate::open()),
            processor,
        )
    }

    pub(crate) async fn fetch_observer_outcome(
        &self,
        op_id: Uuid,
    ) -> (String, Option<serde_json::Value>) {
        sqlx::query_as(
            "SELECT op.state, c.result FROM checklist.operations op
             JOIN checklist.commands c ON (c.principal, c.command_id) = (op.principal, op.command_id)
             WHERE op.id = $1",
        )
        .bind(op_id)
        .fetch_one(&self.pool)
        .await
        .expect("fetch observer outcome")
    }

    pub(crate) async fn start_swappable_runtime(
        scope: &str,
        items: Vec<checklist_integration_core::FakeItemRecord>,
        token: &str,
        display: &str,
    ) -> (
        Self,
        Arc<sources::SwappableSource>,
        checklist_integration_runner::IntegrationRuntime,
        String,
    ) {
        let mut cfg = checklist_integration_core::FakeSourceConfig::default();
        cfg.credentials
            .insert(token.into(), sources::valid_token_behavior(display));
        cfg.scopes.push(sources::mock_scope(scope));
        cfg.items.insert(scope.into(), items);
        let src = sources::SwappableSource::new(cfg);
        let registry = Arc::new(
            IntegrationProviderRegistry::builder()
                .register_source(
                    Arc::clone(&src) as Arc<dyn checklist_integration_core::IssueSource>
                )
                .expect("register swappable source")
                .build(),
        );
        let fx = Self::start(Arc::clone(&registry)).await;
        let conn = fx.create_encrypted_connection(token, display).await;
        let link_id = fx.create_link(&conn, "proj-alpha", scope, 25).await;
        let runtime = checklist_integration_runner::IntegrationRuntime::from_edge_client(
            Arc::clone(&fx.primary),
            fx.store.clone(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            registry,
            fx.edge_client.clone(),
        );
        (fx, src, runtime, link_id)
    }

    pub(crate) async fn run_global_check(
        &self,
        runtime: &checklist_integration_runner::IntegrationRuntime,
    ) -> (u64, u64, u64) {
        let admitted = self.admit_owner_global_check().await;
        let done = runtime
            .runner()
            .execute_run(&admitted.run_id)
            .await
            .unwrap();
        assert_eq!(
            done.state,
            checklist_store_integrations::CheckRunState::Succeeded
        );
        (
            done.counts.new,
            done.counts.skipped,
            done.counts.carried_over,
        )
    }

    pub(crate) async fn ticket_activity_notes(&self, task_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT body FROM checklist.messages
             WHERE project_id = 'proj-alpha' AND task_id = $1 AND origin = 'integration_activity'
             ORDER BY created_at ASC",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await
        .expect("query ticket messages")
    }

    pub(crate) async fn teardown(self) {
        self.edge_handle.shutdown();
        self.store.pool().close().await;
        self.pool.close().await;
        bootstrap::drop_temp_db(&self.admin_url, &self.db_name).await;
    }
}
