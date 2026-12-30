//! Minimal PostgreSQL wire statement counter for O(1) statement-count proofs (CL-921).

use crate::fixtures::{Fixture, disposable_endpoint, grant_owner_project};
use checklist_difftest_support::browser::wire_proxy::WireProxy;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_runtime::Store;
use sqlx::postgres::PgPoolOptions;
use std::sync::{Arc, atomic::AtomicUsize};
use uuid::Uuid;

pub(crate) struct Measured {
    pub(crate) f: Fixture,
    proxy: WireProxy,
}

impl Measured {
    pub(crate) async fn new() -> Self {
        let endpoint = disposable_endpoint();
        let db = checklist_test_pg::clone_migrated_database(&endpoint, "identity").await;
        let setup_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(endpoint.clone().database(&db))
            .await
            .unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&setup_pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        setup_pool.close().await;

        let proxy = WireProxy::start(&endpoint).await;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(proxy.connect_options(&endpoint, &db))
            .await
            .unwrap();
        let f = Fixture::with_owner(pool, identity, Arc::new(AtomicUsize::new(0))).await;
        f.store.prepare_event_window().await.unwrap();
        for project in ["project-identity", "other-project"] {
            sqlx::query(
                "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                   policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                   next_ticket_number,next_epic_number,next_triage_number)
                 VALUES ($1,1,$1,'ID','allowed',1,1,1,1,30,10,2,2)",
            )
            .bind(project)
            .execute(&f.pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)")
                .bind(project)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        grant_owner_project(&f.pool, "project-identity").await;
        Self { f, proxy }
    }

    pub(crate) fn reset(&self) {
        self.proxy.counts.reset();
    }

    pub(crate) fn statements(&self) -> usize {
        self.proxy.counts.statements()
    }
}
