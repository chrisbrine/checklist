//! Minimal disposable PG 19 + `FakeIssueSource` harness for `CL-755` tests.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalItem, ExternalScope, FakeIssueSource, FakeItemRecord, LinkFilterConfig,
    LinkMappingConfig, ResolvedCredential, StartMode,
};
use checklist_integration_intake::{
    FetchLinkContext, IntegrationIntakeService, MemoryAttachmentStager, build_edge_credential,
    commit_prepared_atomic,
};
use checklist_store_integrations::IntakeOutcome;
use sqlx::{AssertSqlSafe, PgPool};
use time::OffsetDateTime;

pub(crate) use super::fixtures::{fake_config, github_item, github_manifest};
use crate::common::{TempDb, build_intake_parts, conn_input, link_input};

pub(crate) const PROJ: &str = "proj-cl755";

pub(crate) struct SeededGithubEnv {
    pub(crate) conn_id: String,
    pub(crate) link_id: String,
    pub(crate) creds: BTreeMap<String, ResolvedCredential>,
    pub(crate) service: IntegrationIntakeService,
    pub(crate) stager: Arc<MemoryAttachmentStager>,
}

impl SeededGithubEnv {
    /// Import one item via the production `prepare_item` + `commit_prepared_atomic` path.
    pub(crate) async fn import_item(
        &self,
        fx: &Cl755Fixture,
        item: &ExternalItem,
    ) -> (String, String) {
        let link = fx.store.get_link(&self.link_id).await.unwrap();
        let conn = fx.store.get_connection(&self.conn_id).await.unwrap();
        let storage = fx
            .store
            .load_connection_credential(&conn.id)
            .await
            .unwrap()
            .unwrap();
        let cred = build_edge_credential(&conn, &storage);
        let scope = ExternalScope {
            canonical_id: link.external_scope.clone(),
            display_name: link.scope_display.clone(),
            visibility: link.visibility,
            host: link.host.clone(),
            metadata: BTreeMap::new(),
        };
        let manifest = github_manifest();
        let ctx = FetchLinkContext {
            provider_id: &link.provider_id,
            scope: &scope,
            credential: &cred,
            correlation_id: "cl755-import",
            observed_at: OffsetDateTime::now_utc(),
        };
        let prepared = self
            .service
            .prepare_item(&link, &manifest, ctx, item, &LinkMappingConfig::default())
            .await
            .unwrap();
        let (outcome, _) = commit_prepared_atomic(&fx.primary, &prepared)
            .await
            .unwrap();
        match outcome {
            IntakeOutcome::Created { task_id, item, .. } => (task_id, item.id),
            other => panic!("expected Created outcome, got {other:?}"),
        }
    }
}

pub(crate) struct Cl755Fixture {
    db: TempDb,
}

impl Deref for Cl755Fixture {
    type Target = TempDb;
    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

impl Cl755Fixture {
    pub(crate) async fn open() -> Self {
        let db = TempDb::open("cl755").await;
        seed_project_rows(&db.pool).await;
        Self { db }
    }

    pub(crate) async fn insert_ticket(&self, task_id: &str, key: &str, title: &str) {
        let sql = "INSERT INTO checklist.tickets \
            (project_id, id, revision, key, epic_id, status_id, title, brief, kind, readiness, \
             priority, sort_order, archived, trashed, purged, created_at, updated_at, details) \
            VALUES ($1, $2, 1, $3, $4, $5, $6, '', 'work', 'ready', 'normal', 1, \
                    false, false, false, clock_timestamp(), clock_timestamp(), '{}'::jsonb)";
        sqlx::query(sql)
            .bind(PROJ)
            .bind(task_id)
            .bind(key)
            .bind(format!("{PROJ}-epic-1"))
            .bind(format!("{PROJ}-s-q"))
            .bind(title)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(crate) async fn seed_connection(&self, provider: &str, host: &str) -> String {
        let input = conn_input(provider, host, CredentialKind::FineGrainedPat);
        self.store.create_connection(&input).await.unwrap().id
    }

    pub(crate) async fn seed_link(
        &self,
        conn_id: &str,
        provider: &str,
        host: &str,
        scope: &str,
    ) -> String {
        let input = link_input(
            PROJ,
            conn_id,
            (provider, host, scope),
            StartMode::AllOpen,
            25,
            LinkFilterConfig::default(),
        );
        self.store.create_link(&input).await.unwrap().id
    }

    pub(crate) async fn seed_github_env(
        &self,
        scope: &str,
        secret: &str,
        item: ExternalItem,
    ) -> SeededGithubEnv {
        let rec = FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        };
        let src = Arc::new(FakeIssueSource::new(
            github_manifest(),
            fake_config(secret, scope, vec![rec]),
        ));
        let conn_id = self.seed_connection("github", "github.com").await;
        let link_id = self
            .seed_link(&conn_id, "github", "github.com", scope)
            .await;
        let cred = ResolvedCredential::new(CredentialKind::FineGrainedPat, secret, "github.com");
        let creds = BTreeMap::from([(conn_id.clone(), cred)]);
        let (service, stager) = self.build_service(vec![src], creds.clone());
        SeededGithubEnv {
            conn_id,
            link_id,
            creds,
            service,
            stager,
        }
    }

    pub(crate) fn build_service(
        &self,
        sources: Vec<Arc<FakeIssueSource>>,
        creds: BTreeMap<String, ResolvedCredential>,
    ) -> (IntegrationIntakeService, Arc<MemoryAttachmentStager>) {
        let (svc, _, _, stager) = build_intake_parts(&self.primary, sources, creds);
        (svc, stager)
    }

    pub(crate) async fn teardown(self) {
        self.db.teardown().await;
    }
}

async fn seed_project_rows(pool: &PgPool) {
    let stmts = [
        format!(
            "INSERT INTO checklist.projects (id, revision, name, key_prefix, agent_rule_changes, \
             policy_revision, taxonomy_revision, settings_revision, context_revision, closed_days, \
             next_ticket_number, next_epic_number, next_triage_number, created_at, updated_at, details) \
             VALUES ('{PROJ}', 1, 'CL-755 Demo', 'EXT', 'allowed', 1, 1, 1, 1, 30, 10, 1, 1, \
                     clock_timestamp(), clock_timestamp(), '{{}}'::jsonb)"
        ),
        format!("INSERT INTO checklist.project_removal_fences VALUES ('{PROJ}', 0)"),
        format!("INSERT INTO checklist.project_work_fences VALUES ('{PROJ}')"),
        format!(
            "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order, retired, updated_at) \
             VALUES ('{PROJ}', '{PROJ}-s-q', 1, 'Queued', 'queued', 1, false, clock_timestamp()), \
                    ('{PROJ}', '{PROJ}-s-d', 1, 'Done', 'done', 2, false, clock_timestamp())"
        ),
        format!(
            "INSERT INTO checklist.epics (project_id, id, key, revision, name, created_at, updated_at, details) \
             VALUES ('{PROJ}', '{PROJ}-epic-1', 'EXT-E1', 1, 'Default Epic', clock_timestamp(), clock_timestamp(), '{{}}'::jsonb)"
        ),
    ];
    for sql in stmts {
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(pool)
            .await
            .unwrap();
    }
}
