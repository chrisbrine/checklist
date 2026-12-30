//! Restricted `checklist_recovery` PostgreSQL role fixture matching live
//! production grants before and after migration `070262_recovery_work_fence_grant.sql`.

use crate::suite_pass40_cl845::identity_fixture::disposable_endpoint;
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const MIG_070262: &str =
    include_str!("../../../checklist-store-core/migrations/070262_recovery_work_fence_grant.sql");

/// Live production `checklist_recovery` grants before `070262` (all table,
/// sequence, and column privileges verified on Nalgrove; omits `project_work_fences`).
const PROD_RECOVERY_GRANTS: &[&str] = &[
    "GRANT USAGE ON SCHEMA checklist TO {role}",
    "GRANT SELECT ON ALL TABLES IN SCHEMA checklist TO {role}",
    "GRANT USAGE ON ALL SEQUENCES IN SCHEMA checklist TO {role}",
    "GRANT INSERT, UPDATE ON checklist.commands, checklist.worker_jobs,
     checklist.internal_receipts, checklist.backup_capture_barriers,
     checklist.backup_capture_locators, checklist.backup_generation_deltas,
     checklist.backup_generations, checklist.backup_object_pins,
     checklist.backup_objects, checklist.backup_sealed_objects,
     checklist.clear_schedules, checklist.event_fence_counters,
     checklist.object_removal_intents, checklist.objects, checklist.storage_holds,
     checklist.storage_jobs, checklist.storage_job_items TO {role}",
    "GRANT INSERT ON checklist.event_ids, checklist.events, checklist.portable_exports,
     checklist.portable_export_items, checklist.payloads, checklist.payload_parts TO {role}",
    "GRANT INSERT, DELETE ON checklist.epic_unproven_sources TO {role}",
    "GRANT INSERT, UPDATE, DELETE ON checklist.epic_ref_targets, checklist.epic_ref_shapes,
     checklist.epic_ref_shape_keys, checklist.epic_ref_sources, checklist.epic_ref_edges,
     checklist.ticket_category_counters, checklist.retention_record_proofs TO {role}",
    "GRANT UPDATE ON checklist.installation, checklist.object_references,
     checklist.operations, checklist.promotion_boundary, checklist.tickets TO {role}",
    "GRANT UPDATE (last_backup_proof_order) ON checklist.storage_job_descriptor_pages TO {role}",
    "GRANT UPDATE (expires_at) ON checklist.transfer_grants TO {role}",
    "GRANT UPDATE (id) ON checklist.projects TO {role}",
    "GRANT UPDATE (epoch) ON checklist.store_removal_fence,
     checklist.project_removal_fences TO {role}",
    "GRANT UPDATE (singleton) ON checklist.epic_reference_fence TO {role}",
    "GRANT UPDATE (display_label) ON checklist.issuer_bindings TO {role}",
    "GRANT UPDATE (project_id) ON checklist.project_grants TO {role}",
    "GRANT UPDATE (challenge_id) ON checklist.owner_proofs TO {role}",
    "GRANT UPDATE (issuer_id) ON checklist.identity_machines TO {role}",
    "GRANT UPDATE (id) ON checklist.workspace_grants, checklist.sessions TO {role}",
    "GRANT UPDATE (workspace_id) ON checklist.identity_workspace_capabilities TO {role}",
    "GRANT UPDATE (session_id) ON checklist.identity_broker_sessions TO {role}",
    "GRANT DELETE ON checklist.backup_capture_locators,
     checklist.backup_generation_deltas, checklist.backup_object_pins,
     checklist.backup_objects, checklist.backup_sealed_objects,
     checklist.clear_schedules TO {role}",
];

pub(crate) struct RecoveryRole {
    pub(crate) name: String,
    db: String,
}

impl RecoveryRole {
    /// Create a non-superuser role mirroring live production `checklist_recovery`
    /// privileges BEFORE migration `070262` (omitting `project_work_fences` write grants).
    pub(crate) async fn create(admin: &PgPool) -> Self {
        let db: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(admin)
            .await
            .unwrap();
        let suffix = &Uuid::new_v4().simple().to_string()[..10];
        let name = format!("cl845_rec_{suffix}");
        let setup = [
            format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT"),
            format!("GRANT CONNECT ON DATABASE {db} TO {name}"),
        ];
        for sql in setup {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(admin)
                .await
                .unwrap();
        }
        for template in PROD_RECOVERY_GRANTS {
            let sql = template.replace("{role}", &name);
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(admin)
                .await
                .unwrap();
        }
        Self { name, db }
    }

    pub(crate) async fn connect(&self) -> PgPool {
        let ep = disposable_endpoint()
            .database(&self.db)
            .username(&self.name);
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(ep)
            .await
            .expect("connect restricted recovery role")
    }

    pub(crate) async fn drop(self, admin: &PgPool) {
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!("DROP OWNED BY {}", self.name)))
            .execute(admin)
            .await;
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
            "REVOKE ALL ON DATABASE {} FROM {}",
            self.db, self.name
        )))
        .execute(admin)
        .await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP ROLE IF EXISTS {}",
            self.name
        )))
        .execute(admin)
        .await
        .unwrap();
    }
}

pub(crate) async fn apply_grant_migration(admin: &PgPool, role_name: &str) {
    sqlx::raw_sql(MIG_070262).execute(admin).await.unwrap();
    let (ins, upd): (bool, bool) = sqlx::query_as(
        "SELECT has_table_privilege($1,'checklist.project_work_fences','INSERT'),
                has_column_privilege($1,'checklist.project_work_fences','project_id','UPDATE')",
    )
    .bind(role_name)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(
        (ins, upd),
        (true, true),
        "070262 must grant project_work_fences privs"
    );
}
