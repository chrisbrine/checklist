//! Display immutable review evidence without granting approval for earlier files.

use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub const INSPECTION_PAGE_ROWS: usize = 50;

pub struct InspectionPage {
    pub basis: String,
    pub total: usize,
    pub targets: Vec<Value>,
}

pub async fn project_manifest(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    manifest: &Value,
) -> Result<Vec<Value>, Error> {
    project_targets(db, (project, task), manifest_candidates(manifest)).await
}

pub async fn manifest_page(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    manifest: &str,
    offset: usize,
) -> Result<InspectionPage, Error> {
    let (revision, digest, record): (i64, String, Value) = sqlx::query_as(
        "SELECT revision::bigint,encode(digest,'hex'),jsonb_build_object(
            'evidence',jsonb_build_object('artifact_refs',details->'evidence'->'artifact_refs'),
            'inspection_snapshots',details->'inspection_snapshots','created_at',created_at)
         FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(project)
    .bind(task)
    .bind(manifest)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let candidates = manifest_candidates(&record);
    let total = candidates.len();
    let selected = candidates
        .into_iter()
        .skip(offset)
        .take(INSPECTION_PAGE_ROWS)
        .collect();
    let targets = project_targets(db, (project, task), selected).await?;
    Ok(InspectionPage {
        basis: format!("{revision}:{digest}"),
        total,
        targets,
    })
}

pub async fn prior_review(
    db: &mut PgConnection,
    project_id: &str,
    task: &str,
    manifest: &str,
) -> Result<Vec<Value>, Error> {
    let manifests: Vec<Value> = sqlx::query_scalar(include_str!("prior_review_inspection.sql"))
        .bind(project_id)
        .bind(task)
        .bind(manifest)
        .bind(INSPECTION_PAGE_ROWS as i64)
        .fetch_all(&mut *db)
        .await?;
    let candidates = manifests
        .iter()
        .flat_map(manifest_candidates)
        .take(INSPECTION_PAGE_ROWS)
        .collect();
    project_targets(db, (project_id, task), candidates).await
}

pub(super) async fn prior_request(
    db: &mut PgConnection,
    request: &Value,
) -> Result<Vec<Value>, Error> {
    let Some(task) = request["task_id"].as_str() else {
        return Ok(Vec::new());
    };
    let project_id = request["project_id"].as_str().ok_or(Error::Conflict)?;
    let id = request["id"].as_str().ok_or(Error::Conflict)?;
    let earlier: Option<Value> = sqlx::query_scalar(
        "SELECT details->'form_history' FROM checklist.human_requests
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND details ? 'form_history'",
    )
    .bind(project_id)
    .bind(task)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    let candidates = earlier
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .rev()
        .filter_map(previous_form)
        .take(INSPECTION_PAGE_ROWS)
        .collect();
    project_targets(db, (project_id, task), candidates).await
}

pub fn previous_form(form: &Value) -> Option<Value> {
    let attachment_id = form["target_attachment_id"].as_str()?;
    let recorded = &form["target_inspection"];
    let snapshot = if address(recorded) == Some(attachment_id) {
        recorded
    } else {
        &Value::Null
    };
    let mut candidate = candidate(
        Some(attachment_id),
        &form["target_sha256"],
        snapshot,
        snapshot,
        &form["replaced_at"],
    );
    candidate["form_revision"] = form["form_revision"].clone();
    Some(candidate)
}

pub fn manifest_candidates(manifest: &Value) -> Vec<Value> {
    let snapshots = map_by_address(&manifest["inspection_snapshots"]);
    manifest["evidence"]["artifact_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|raw| {
            let id = address(raw);
            let sha = raw["sha256"].as_str();
            if id.is_none() && sha.is_none() {
                return None;
            }
            let snapshot = id
                .and_then(|id| snapshots.get(&(id, sha)))
                .copied()
                .unwrap_or(raw);
            Some(candidate(
                id,
                &raw["sha256"],
                raw,
                snapshot,
                &manifest["created_at"],
            ))
        })
        .collect()
}

fn map_by_address(entries: &Value) -> BTreeMap<(&str, Option<&str>), &Value> {
    entries
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(((address(entry)?, entry["sha256"].as_str()), entry)))
        .collect()
}

fn address(entry: &Value) -> Option<&str> {
    let attachment = entry["attachment_id"].as_str();
    let artifact = entry["artifact_id"].as_str();
    if attachment.zip(artifact).is_some_and(|(a, b)| a != b) {
        return None;
    }
    attachment.or(artifact)
}

fn candidate(
    id: Option<&str>,
    digest: &Value,
    observed: &Value,
    locator: &Value,
    recorded_at: &Value,
) -> Value {
    let mut result = json!({"attachment_id":id,
        "name":locator["name"].as_str().or(observed["name"].as_str()).or(id).unwrap_or("Recorded file"),
        "sha256":locator["sha256"].as_str().or(digest.as_str()),
        "recorded_at": locator.get("recorded_at").unwrap_or(recorded_at)});
    for field in [
        "object_id",
        "object_version",
        "attachment_revision",
        "size",
        "project_id",
        "task_id",
    ] {
        if let Some(value) = locator.get(field) {
            result[field] = value.clone();
        }
    }
    result
}

pub async fn project_targets(
    db: &mut PgConnection,
    scope: (&str, &str),
    candidates: Vec<Value>,
) -> Result<Vec<Value>, Error> {
    if candidates.is_empty() {
        return Ok(candidates);
    }
    let mut projected: Vec<Value> = sqlx::query_scalar(include_str!("retained_inspection.sql"))
        .bind(scope.0)
        .bind(scope.1)
        .bind(json!(candidates))
        .fetch_all(db)
        .await?;
    for row in &mut projected {
        row["project_id"] = json!(scope.0);
        row["task_id"] = json!(scope.1);
    }
    Ok(projected)
}
