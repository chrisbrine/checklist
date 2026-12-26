//! Disposable PostgreSQL 19 fixture and service wiring for `CL-748` tests.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;

use super::builders::fake_manifest;
use super::driver::IntakeTestService;
use crate::common::{TempDb, build_intake_parts, conn_input, link_input};
use checklist_integration_core::{
    CredentialKind, FakeIssueSource, FakeSourceConfig, LinkFilterConfig, ResolvedCredential,
    StartMode,
};
use checklist_integration_intake::MemoryAttachmentStager;
use sqlx::PgPool;

pub(crate) struct IntakeFixture {
    db: TempDb,
}

impl Deref for IntakeFixture {
    type Target = TempDb;
    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

impl IntakeFixture {
    pub(crate) async fn open() -> Self {
        let fx = Self {
            db: TempDb::open("cl748").await,
        };
        seed_intake_project(&fx.pool, "proj-intake", "Intake Demo", "INT").await;
        fx
    }

    pub(crate) async fn seed_connection(
        &self,
        provider: &str,
        host: &str,
        kind: CredentialKind,
    ) -> String {
        self.store
            .create_connection(&conn_input(provider, host, kind))
            .await
            .unwrap()
            .id
    }

    pub(crate) async fn seed_link(
        &self,
        conn_id: &str,
        coords: (&str, &str, &str),
        start_mode: StartMode,
        per_run_cap: i32,
    ) -> String {
        self.seed_link_with_filters(
            conn_id,
            coords,
            start_mode,
            per_run_cap,
            LinkFilterConfig::default(),
        )
        .await
    }

    pub(crate) async fn seed_link_with_filters(
        &self,
        conn_id: &str,
        coords: (&str, &str, &str),
        start_mode: StartMode,
        per_run_cap: i32,
        filters: LinkFilterConfig,
    ) -> String {
        self.store
            .create_link(&link_input(
                "proj-intake",
                conn_id,
                coords,
                start_mode,
                per_run_cap,
                filters,
            ))
            .await
            .unwrap()
            .id
    }

    pub(crate) fn build_github_service(
        &self,
        conn_id: &str,
        cfg: FakeSourceConfig,
    ) -> IntakeTestService {
        let manifest = fake_manifest(
            "github",
            "GitHub",
            "GitHub issues",
            "github.com",
            &["github.com"],
        );
        let creds = BTreeMap::from([(
            conn_id.to_owned(),
            ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok", "github.com"),
        )]);
        self.build_service(vec![Arc::new(FakeIssueSource::new(manifest, cfg))], creds)
            .0
    }

    pub(crate) fn build_service(
        &self,
        sources: Vec<Arc<FakeIssueSource>>,
        creds: BTreeMap<String, ResolvedCredential>,
    ) -> (IntakeTestService, Arc<MemoryAttachmentStager>) {
        let (inner, registry, fetcher, stager) = build_intake_parts(&self.primary, sources, creds);
        let service = IntakeTestService::new(inner, Arc::clone(&self.primary), registry, fetcher);
        (service, stager)
    }

    pub(crate) async fn count_table(&self, sql: &str) -> i64 {
        self.db.count(sql).await
    }

    pub(crate) async fn teardown(self) {
        self.db.teardown().await;
    }
}

async fn seed_intake_project(pool: &PgPool, id: &str, name: &str, prefix: &str) {
    let mut tx = pool.begin().await.unwrap();
    let project_sql = "INSERT INTO checklist.projects \
        (id, name, key_prefix, revision, agent_rule_changes, policy_revision, \
         taxonomy_revision, settings_revision, context_revision, closed_days, \
         next_ticket_number, next_epic_number, next_triage_number, \
         created_at, updated_at, details) \
        VALUES ($1, $2, $3, 1, 'allowed', 1, 1, 1, 1, 30, 1, 1, 1, \
                clock_timestamp(), clock_timestamp(), '{}'::jsonb)";
    sqlx::query(project_sql)
        .bind(id)
        .bind(name)
        .bind(prefix)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_removal_fences (project_id, generation) VALUES ($1, 0)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences (project_id) VALUES ($1)")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let statuses_sql = "INSERT INTO checklist.statuses \
        (project_id, id, revision, name, category, sort_order, retired, updated_at) \
        VALUES \
            ($1, $1 || '-status-q', 1, 'Queued', 'queued', 1, false, clock_timestamp()), \
            ($1, $1 || '-status-i', 1, 'In Progress', 'in_progress', 2, false, clock_timestamp()), \
            ($1, $1 || '-status-d', 1, 'Done', 'done', 3, false, clock_timestamp()), \
            ($1, $1 || '-status-c', 1, 'Canceled', 'canceled', 4, false, clock_timestamp())";
    sqlx::query(statuses_sql)
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
