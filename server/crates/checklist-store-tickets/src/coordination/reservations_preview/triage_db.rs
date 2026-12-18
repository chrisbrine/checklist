//! Triage-member proposal and task-key loaders for `work_reservations_preview` (CL-654).

use super::paths::{LaneProposal, NormalizedFileScope, ProposalInput, ScopeAccess};
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::BTreeMap;

type TriageMemberRow = (String, String, Option<String>, Option<String>);
type AttemptResRow = (String, String, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<i32>);
type AttemptScopesMap = (BTreeMap<String, Vec<NormalizedFileScope>>, BTreeMap<String, Vec<LaneProposal>>);

pub(super) async fn load_task_keys(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<BTreeMap<String, String>, Fault> {
    if task_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id::text, key FROM checklist.tickets
         WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged AND NOT trashed",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn ensure_triage_exists(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<(), Fault> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.triages WHERE project_id=$1 AND id=$2)",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_one(db)
    .await?;
    if !ok {
        return Err(Fault::Rule("NOT_FOUND", serde_json::json!({"field": "triage_id"})));
    }
    Ok(())
}

pub(super) async fn load_triage_proposals(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
) -> Result<Vec<ProposalInput>, Fault> {
    let rows: Vec<TriageMemberRow> = sqlx::query_as(
        "SELECT t.id::text, t.key, t.active_attempt_id::text,
                lower(NULLIF(trim(a.details->>'waiting_for_resource'), ''))
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         LEFT JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.id=t.active_attempt_id AND a.state='active'
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL
           AND NOT t.purged AND NOT t.trashed
         ORDER BY m.joined_at ASC, t.key ASC LIMIT 50",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(&mut *db)
    .await?;
    let attempt_ids: Vec<String> = rows.iter().filter_map(|r| r.2.clone()).collect();
    let (mut files_by_attempt, mut lanes_by_attempt) =
        load_attempt_scopes(db, project, &attempt_ids).await?;
    Ok(rows
        .into_iter()
        .map(|(task_id, key, attempt_id, shared)| {
            let file_scopes = attempt_id.as_ref().and_then(|a| files_by_attempt.remove(a)).unwrap_or_default();
            let lane_scopes = attempt_id.as_ref().and_then(|a| lanes_by_attempt.remove(a)).unwrap_or_default();
            let scope_known = !file_scopes.is_empty();
            ProposalInput {
                task_id,
                key: Some(key),
                attempt_id,
                storage_id: None,
                scope_known,
                file_scopes,
                lane_scopes,
                shared_resources: shared.into_iter().collect(),
            }
        })
        .collect())
}

async fn load_attempt_scopes(
    db: &mut PgConnection,
    project: &str,
    attempt_ids: &[String],
) -> Result<AttemptScopesMap, Fault> {
    let mut files: BTreeMap<String, Vec<NormalizedFileScope>> = BTreeMap::new();
    let mut lanes: BTreeMap<String, Vec<LaneProposal>> = BTreeMap::new();
    if attempt_ids.is_empty() {
        return Ok((files, lanes));
    }
    let res_rows: Vec<AttemptResRow> = sqlx::query_as(
        "SELECT attempt_id::text, scope_kind, permission, storage_id::text,
                canonical_path, declared_path, lane_id, units
         FROM checklist.reservations
         WHERE project_id=$1 AND attempt_id=ANY($2::text[]) AND released_at IS NULL
         ORDER BY attempt_id, ordinal ASC",
    )
    .bind(project)
    .bind(attempt_ids)
    .fetch_all(db)
    .await?;
    for row in res_rows {
        push_attempt_scope_row(row, &mut files, &mut lanes);
    }
    Ok((files, lanes))
}

fn push_attempt_scope_row(
    (aid, kind, perm, sid, canon, decl, lane_id, units): AttemptResRow,
    files: &mut BTreeMap<String, Vec<NormalizedFileScope>>,
    lanes: &mut BTreeMap<String, Vec<LaneProposal>>,
) {
    if kind == "file"
        && let Some(canonical_path) = canon
    {
        let access = if perm == "read" { ScopeAccess::Read } else { ScopeAccess::Write };
        files.entry(aid).or_default().push(NormalizedFileScope {
            declared_path: decl.unwrap_or_else(|| canonical_path.clone()),
            canonical_path,
            access,
            storage_id: sid,
        });
    } else if kind == "lane"
        && let (Some(lane_id), Some(u)) = (lane_id, units)
    {
        lanes.entry(aid).or_default().push(LaneProposal { lane_id, units: i64::from(u) });
    }
}
