//! Gate verdict lookups for review recording and completion.
use checklist_store_projects::{Fault, id};
use serde_json::Value;
use sqlx::PgConnection;

pub async fn accepted_verdicts(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    manifest: &str,
    current_revision: i64,
) -> Result<Vec<String>, Fault> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets t JOIN checklist.manifests m
          ON m.project_id=t.project_id AND m.task_id=t.id AND m.id=t.current_manifest_id
          WHERE t.project_id=$1 AND t.id=$2 AND m.id=$3 AND m.acceptance_revision=$4
           AND COALESCE((t.details->>'acceptance_revision')::bigint,1)=$4)",
    )
    .bind(p)
    .bind(task)
    .bind(manifest)
    .bind(current_revision)
    .fetch_one(&mut *db)
    .await?;
    if !current {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(sqlx::query_scalar(
        "WITH latest AS (
          SELECT DISTINCT ON (gate) id,gate,state,details
           FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3
           ORDER BY gate,created_at DESC,id DESC
         )
         SELECT v.id::text FROM latest q JOIN checklist.reviews v ON v.project_id=$1 AND v.task_id=$2
          AND v.manifest_id=$3 AND v.review_request_id=q.id AND v.gate=q.gate AND v.id=q.details->>'latest_verdict_id'
         JOIN checklist.manifests m ON m.project_id=$1 AND m.task_id=$2 AND m.id=$3
         WHERE q.state='pass' AND v.verdict='pass' AND m.details->'required_gates' ? q.gate
          AND (q.gate <> 'human_approval' OR EXISTS(
             SELECT 1 FROM checklist.request_responses rsp JOIN checklist.owner_proofs proof ON proof.challenge_id=rsp.proof_id
              JOIN checklist.human_requests h ON h.project_id=rsp.project_id AND h.id=rsp.request_id
              WHERE h.project_id=$1 AND h.task_id=$2 AND h.target_manifest_id=$3
                AND h.id=v.details->>'human_request_id' AND rsp.id=v.details->>'human_response_id'
                AND rsp.origin='owner_verified' AND proof.action='human_request_answer'
                AND proof.principal=v.actor AND proof.challenge_id=CASE WHEN pg_input_is_valid(v.details->>'owner_proof_id','uuid') AND (v.details->>'owner_proof_id')~'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN (v.details->>'owner_proof_id')::uuid END))
         ORDER BY q.gate",
    ).bind(p).bind(task).bind(manifest).fetch_all(db).await?)
}
pub async fn superseded_verdict<'a>(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    args: &'a Value,
    gate: &str,
) -> Result<Option<&'a str>, Fault> {
    let Some(previous) = args.get("supersedes_verdict_id").map(id).transpose()? else {
        return Ok(None);
    };
    let right: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.reviews WHERE project_id=$1 AND task_id=$2 AND id=$3 AND gate=$4)",
    ).bind(project).bind(task).bind(previous).bind(gate).fetch_one(db).await?;
    if !right {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(Some(previous))
}
