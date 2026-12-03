use super::super::preview_payloads;
use super::Owned;
use checklist_store_core::Error;
use sqlx::PgConnection;

// Immediate foreign keys are ordered here. The baseline already defers
// the ticket/attempt/manifest/review cycle to transaction commit.
const REMOVAL_ORDER: &[(&str, &str)] = &[
    (
        "deliveries",
        "DELETE FROM checklist.delivery_effect_attempts WHERE project_id=$1 AND delivery_id=ANY($2)",
    ),
    (
        "deliveries",
        "DELETE FROM checklist.deliveries WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "directions",
        "DELETE FROM checklist.direction_dispositions WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "messages",
        "DELETE FROM checklist.messages WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "responses",
        "DELETE FROM checklist.request_responses WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "requests",
        "DELETE FROM checklist.human_requests WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "findings",
        "DELETE FROM checklist.findings WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "reviews",
        "DELETE FROM checklist.reviews WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "review_requests",
        "DELETE FROM checklist.review_requests WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "manifests",
        "DELETE FROM checklist.manifest_contributors WHERE project_id=$1 AND manifest_id=ANY($2)",
    ),
    (
        "manifests",
        "DELETE FROM checklist.manifests WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "handoffs",
        "DELETE FROM checklist.handoffs WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "attempts",
        "DELETE FROM checklist.historical_file_scopes WHERE project_id=$1 AND attempt_id=ANY($2)",
    ),
    (
        "attempts",
        "DELETE FROM checklist.reservations WHERE project_id=$1 AND attempt_id=ANY($2)",
    ),
    (
        "attempts",
        "DELETE FROM checklist.attempts WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "import",
        "DELETE FROM checklist.import_records WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "workflow",
        "DELETE FROM checklist.workflow_records WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "archive_job_pages",
        "DELETE FROM checklist.storage_job_descriptor_pages WHERE project_id=$1 AND page_id=ANY($2)",
    ),
    (
        "archive_jobs",
        "DELETE FROM checklist.storage_job_items i USING checklist.storage_jobs j
             WHERE j.project_id=$1 AND j.id=ANY($2) AND i.job_id=j.id",
    ),
    (
        "archive_jobs",
        "DELETE FROM checklist.storage_jobs WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "attachments",
        "DELETE FROM checklist.attachments WHERE project_id=$1 AND id=ANY($2)",
    ),
    (
        "relations",
        "DELETE FROM checklist.relations WHERE project_id=$1 AND id=ANY($2)",
    ),
];

pub(super) async fn remove_records(
    db: &mut PgConnection,
    p: &str,
    removed: &[Owned],
) -> Result<(), Error> {
    let previews: Vec<_> = removed
        .iter()
        .filter(|entry| entry.family == "cleanup_preview")
        .map(|entry| entry.id.as_str())
        .collect();
    let payloads = preview_payloads::remove_previews(db, p, &previews).await?;
    for &(family, sql) in REMOVAL_ORDER {
        let ids: Vec<_> = removed
            .iter()
            .filter(|entry| entry.family == family)
            .map(|entry| &entry.id)
            .collect();
        if !ids.is_empty() {
            sqlx::query(sql).bind(p).bind(ids).execute(&mut *db).await?;
        }
    }
    preview_payloads::discard_unowned(db, &payloads).await
}
