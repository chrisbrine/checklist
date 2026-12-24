//! Evidence hydration queries for bounded candidate ticket sets (`work_impact_preview`, CL-726).

use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeMap;

#[derive(sqlx::FromRow)]
pub(crate) struct FindingRow {
    pub(crate) id: String,
    pub(crate) task_id: String,
    pub(crate) revision: i64,
    pub(crate) gate: String,
    pub(crate) severity: String,
    pub(crate) state: String,
    pub(crate) body: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ReviewRow {
    pub(crate) id: String,
    pub(crate) task_id: String,
    pub(crate) revision: i64,
    pub(crate) manifest_id: String,
    pub(crate) actor: String,
    pub(crate) gate: String,
    pub(crate) verdict: String,
    pub(crate) blocked_on: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) checks: Value,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ManifestRow {
    pub(crate) id: String,
    pub(crate) task_id: String,
    pub(crate) revision: i64,
    pub(crate) digest: String,
    pub(crate) acceptance_revision: i64,
    pub(crate) evidence: Value,
    pub(crate) author_principal: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct SourceCaptureRow {
    pub(crate) id: String,
    pub(crate) task_id: String,
    pub(crate) attempt_id: Option<String>,
    pub(crate) revision: i64,
    pub(crate) state: String,
    pub(crate) sha256: Option<String>,
    pub(crate) base_revision: Option<String>,
    pub(crate) acceptance_revision: Option<i64>,
    pub(crate) instruction_refs: Value,
}

#[derive(sqlx::FromRow)]
pub(crate) struct CheckpointRow {
    pub(crate) task_id: String,
    pub(crate) touched_paths: Value,
}

#[derive(sqlx::FromRow)]
pub(crate) struct AttachmentRow {
    pub(crate) id: String,
    pub(crate) task_id: String,
    pub(crate) revision: i64,
    pub(crate) artifact_id: Option<String>,
    pub(crate) name: String,
    pub(crate) mode: String,
    pub(crate) sha256: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct RelationRow {
    pub(crate) id: String,
    pub(crate) revision: i64,
    pub(crate) owner_task_id: String,
    pub(crate) relation: String,
    pub(crate) other_task_id: String,
    pub(crate) other_key: String,
}

#[derive(Default)]
pub(crate) struct HydratedImpactEvidence {
    pub(crate) findings: BTreeMap<String, Vec<FindingRow>>,
    pub(crate) reviews: BTreeMap<String, Vec<ReviewRow>>,
    pub(crate) manifests: BTreeMap<String, Vec<ManifestRow>>,
    pub(crate) captures: BTreeMap<String, Vec<SourceCaptureRow>>,
    pub(crate) checkpoints: BTreeMap<String, Vec<CheckpointRow>>,
    pub(crate) attachments: BTreeMap<String, Vec<AttachmentRow>>,
    pub(crate) relations: BTreeMap<String, Vec<RelationRow>>,
}

pub(crate) async fn hydrate_evidence(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<HydratedImpactEvidence, ReadError> {
    if task_ids.is_empty() {
        return Ok(HydratedImpactEvidence::default());
    }
    let findings: Vec<FindingRow> = sqlx::query_as(include_str!("../sql/findings.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    let reviews: Vec<ReviewRow> = sqlx::query_as(include_str!("../sql/reviews.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    let manifests: Vec<ManifestRow> = sqlx::query_as(include_str!("../sql/manifests.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    let captures: Vec<SourceCaptureRow> =
        sqlx::query_as(include_str!("../sql/source_captures.sql"))
            .bind(project)
            .bind(task_ids)
            .fetch_all(&mut *db)
            .await?;
    let checkpoints: Vec<CheckpointRow> = sqlx::query_as(include_str!("../sql/checkpoints.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    let attachments: Vec<AttachmentRow> = sqlx::query_as(include_str!("../sql/attachments.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    let relations: Vec<RelationRow> = sqlx::query_as(include_str!("../sql/relations.sql"))
        .bind(project)
        .bind(task_ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(HydratedImpactEvidence {
        findings: group_by(findings, |r| r.task_id.clone()),
        reviews: group_by(reviews, |r| r.task_id.clone()),
        manifests: group_by(manifests, |r| r.task_id.clone()),
        captures: group_by(captures, |r| r.task_id.clone()),
        checkpoints: group_by(checkpoints, |r| r.task_id.clone()),
        attachments: group_by(attachments, |r| r.task_id.clone()),
        relations: group_by(relations, |r| r.owner_task_id.clone()),
    })
}

fn group_by<T>(items: Vec<T>, key: impl Fn(&T) -> String) -> BTreeMap<String, Vec<T>> {
    let mut map: BTreeMap<String, Vec<T>> = BTreeMap::new();
    for item in items {
        map.entry(key(&item)).or_default().push(item);
    }
    map
}
