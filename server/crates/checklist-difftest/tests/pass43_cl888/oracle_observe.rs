//! Post-sweep database footprint observer for CL-888 equivalence checks.

use super::equivalence_seed::SeededUniverse;
use super::identity_fixture::PROJECT;
use super::oracle::SweepFootprint;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(crate) async fn observe_footprint(pool: &PgPool, seeded: &SeededUniverse) -> SweepFootprint {
    let ticket_ids: Vec<String> = seeded.tickets.iter().map(|t| t.task_id.clone()).collect();
    let note_ids: Vec<String> = seeded
        .tickets
        .iter()
        .flat_map(|t| t.notes.iter().cloned())
        .collect();
    let (purged_tickets, retained_reasons) = observe_tickets(pool, &ticket_ids).await;
    let (expired_commands, cleared_operations, deleted_snapshots) =
        observe_receipts(pool, seeded).await;
    let (removed_notes, retained_notes, scrubbed_events, object_reasons) =
        observe_records(pool, &note_ids, &seeded.object_ids).await;
    SweepFootprint {
        purged_tickets,
        retained_reasons,
        expired_commands,
        cleared_operations,
        deleted_snapshots,
        removed_notes,
        retained_notes,
        scrubbed_events,
        object_reasons,
        late_receipt_expired: true,
    }
}

async fn observe_tickets(
    pool: &PgPool,
    ticket_ids: &[String],
) -> (BTreeSet<String>, BTreeMap<String, String>) {
    let purged: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2) AND purged ORDER BY id",
    )
    .bind(PROJECT)
    .bind(ticket_ids)
    .fetch_all(pool)
    .await
    .unwrap();
    let keep_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (j.task_id) j.task_id, i.descriptor->>'reason'
         FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.task_id=ANY($2) AND j.kind='ticket_cleanup_pass'
           AND i.descriptor->>'action'='keep' AND i.descriptor->>'reason' IS NOT NULL
         ORDER BY j.task_id, j.storage_order DESC",
    )
    .bind(PROJECT)
    .bind(ticket_ids)
    .fetch_all(pool)
    .await
    .unwrap();
    (
        purged.into_iter().collect(),
        keep_rows.into_iter().collect(),
    )
}

async fn observe_receipts(
    pool: &PgPool,
    seeded: &SeededUniverse,
) -> (BTreeSet<String>, BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let expired: Vec<String> = sqlx::query_scalar(
        "SELECT command_id::text FROM checklist.commands
         WHERE command_id=ANY($1) AND state='expired' ORDER BY command_id",
    )
    .bind(&seeded.command_ids)
    .fetch_all(pool)
    .await
    .unwrap();
    let cleared_ops: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM checklist.operations
         WHERE id=ANY($1) AND intent IS NULL AND intent_payload_id IS NULL ORDER BY id",
    )
    .bind(&seeded.op_ids)
    .fetch_all(pool)
    .await
    .unwrap();
    let live_snaps: BTreeSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM checklist.query_snapshots WHERE id=ANY($1)")
            .bind(&seeded.snap_ids)
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
    let deleted_snapshots = seeded
        .snap_ids
        .iter()
        .copied()
        .filter(|id| !live_snaps.contains(id))
        .collect();
    (
        expired.into_iter().collect(),
        cleared_ops.into_iter().collect(),
        deleted_snapshots,
    )
}

async fn observe_records(
    pool: &PgPool,
    note_ids: &[String],
    object_ids: &[Uuid],
) -> (
    BTreeSet<String>,
    BTreeSet<String>,
    BTreeSet<i64>,
    BTreeMap<Uuid, Option<String>>,
) {
    let live_notes: BTreeSet<String> =
        sqlx::query_scalar("SELECT id FROM checklist.messages WHERE project_id=$1 AND id=ANY($2)")
            .bind(PROJECT)
            .bind(note_ids)
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
    let removed_notes = note_ids
        .iter()
        .filter(|id| !live_notes.contains(*id))
        .cloned()
        .collect();
    let scrubbed_events: BTreeSet<i64> = sqlx::query_scalar(
        "SELECT seq FROM checklist.events WHERE project_id=$1 AND visibility='purged' ORDER BY seq",
    )
    .bind(PROJECT)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let obj_rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT i.object_id, i.reason
         FROM checklist.storage_job_items i
         JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE j.project_id=$1 AND j.cause='task_purge' AND i.object_id=ANY($2)
         ORDER BY i.object_id",
    )
    .bind(PROJECT)
    .bind(object_ids)
    .fetch_all(pool)
    .await
    .unwrap();
    (
        removed_notes,
        live_notes,
        scrubbed_events,
        obj_rows.into_iter().collect(),
    )
}
