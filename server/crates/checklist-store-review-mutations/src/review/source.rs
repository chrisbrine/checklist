use super::{Fault, Result, attempts};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::{collections::BTreeSet, sync::Arc};

pub type Archives = Arc<[checklist_store_native::source_capture::ArchiveVerification]>;
type Selection = (String, String, String);

/// A stale member of an independently completing batch does not undo holds
/// for its siblings. Other errors still abort the encompassing transaction.
pub async fn hold_source_selection(
    db: &mut sqlx::PgTransaction<'_>,
    method: &str,
    project: &str,
    task: &str,
    attempt: &str,
    capture: &str,
) -> std::result::Result<
    Option<checklist_store_native::source_capture::ArchiveHold>,
    checklist_store_projects::ReadError,
> {
    use checklist_store_native::source_capture::hold_record;
    use checklist_store_projects::ReadError;

    if !matches!(method, "batch_complete_passing" | "work_submit_prepare" | "work_validate") {
        return hold_record(db, project, task, attempt, capture).await;
    }
    let mut member = db.begin().await?;
    match hold_record(&mut member, project, task, attempt, capture).await {
        Ok(hold) => {
            member.commit().await?;
            Ok(hold)
        }
        Err(ReadError::Rule("EVIDENCE_STALE", _)) => {
            member.rollback().await?;
            Ok(None)
        }
        Err(error) => {
            member.rollback().await?;
            Err(error)
        }
    }
}

pub fn source_workflow(method: &str) -> bool {
    matches!(
        method,
        "work_submit"
            | "batch_submit"
            | "human_request_create"
            | "human_request_revise"
            | "human_request_answer"
            | "review_context"
            | "review_prepare"
            | "review_request"
            | "review_record"
            | "review_draft_save"
            | "review_draft_submit"
            | "review_evidence_add"
            | "work_claim"
            | "work_takeover"
            | "task_complete"
            | "release_set_complete"
            | "batch_claim"
            | "batch_review_record"
            | "batch_complete_passing"
            | "review_batch_inputs"
            | "work_submit_prepare" | "review_prepare_assessment" | "work_validate"
            | "triage_transition"
    )
}

pub async fn source_selections(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<Selection>> {
    let (method, args) = if method == "work_validate" {
        match args["operation"].as_str() { Some(op @ ("work_submit" | "batch_submit" | "review_record" | "batch_review_record")) => (op, &args["payload"]), _ => return Ok(Vec::new()) }
    } else { (method, args) };
    if matches!(method, "work_submit" | "batch_submit") {
        return submitted(db, project, method, args).await;
    }
    if method == "work_submit_prepare" {
        return checklist_store_review::submit_prepare::source_selections(db, project, args).await;
    }
    if !source_workflow(method) {
        return Ok(Vec::new());
    }
    if method == "batch_complete_passing" {
        let manifests =
            super::batches::completion_manifests(db, project, &args["batch_id"]).await?;
        return Ok(sqlx::query_as(
            "SELECT DISTINCT task_id::text,attempt_id::text,
                details->'evidence'->'source_capture'->>'capture_id'
             FROM checklist.manifests
             WHERE project_id=$1 AND id=ANY($2::text[]) AND attempt_id IS NOT NULL
               AND details->'evidence'->'source_capture'->>'format'=$3
             ORDER BY 1,2,3",
        )
        .bind(project)
        .bind(manifests)
        .bind(checklist_store_native::source_capture::FORMAT)
        .fetch_all(db)
        .await?);
    }
    if matches!(
        method,
        "human_request_create" | "human_request_revise" | "human_request_answer"
    ) {
        return approval_source(db, project, method, args).await;
    }
    let requests = requests(db, project, method, args).await?;
    selected(db, project, requests, Selectors::new(method, args)).await
}

async fn approval_source(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<Selection>> {
    let creation = method == "human_request_create";
    if creation && !args["target_attachment_id"].is_string() {
        return Ok(Vec::new());
    }
    // Create and revise may infer the gate from the attachment. Only the
    // ticket's current manifest can bind, and binding rechecks it under lock.
    // Answer must match the exact persisted human request and its live gate.
    Ok(sqlx::query_as(
        "SELECT m.task_id::text,m.attempt_id::text,m.details->'evidence'->'source_capture'->>'capture_id'
         FROM checklist.tickets t
         JOIN checklist.manifests m ON m.project_id=t.project_id
             AND m.task_id=t.id AND m.id=t.current_manifest_id
         WHERE t.project_id=$1 AND (
             ($2 AND t.id=$3) OR (NOT $2 AND EXISTS(
                 SELECT FROM checklist.human_requests h
                 LEFT JOIN checklist.review_requests r ON r.project_id=h.project_id
                     AND r.id=h.details->>'review_request_id' AND r.task_id=h.task_id
                     AND r.manifest_id=h.target_manifest_id
                 WHERE h.project_id=t.project_id AND h.task_id=t.id AND h.id=$4
                   AND h.state='pending' AND h.revision=$5
                   AND (($7 AND r.state='human_pending' AND r.details->>'human_request_id'=h.id
                            AND r.manifest_id=m.id)
                        OR (NOT $7 AND (h.target_attachment_id IS NOT NULL OR $8)))
             ))
         )
           AND m.attempt_id IS NOT NULL AND m.details->'evidence'->'source_capture'->>'format'=$6",
    ).bind(project).bind(creation).bind(args["task_id"].as_str()).bind(args["request_id"].as_str())
        .bind(args["expected_revision"].as_i64()).bind(checklist_store_native::source_capture::FORMAT)
        .bind(method == "human_request_answer").bind(args["patch"]["target_attachment_id"].is_string())
        .fetch_all(db).await?)
}

async fn submitted(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<Selection>> {
    let mut selected = BTreeSet::new();
    let submissions = if method == "work_submit" {
        std::slice::from_ref(args)
    } else {
        super::input(super::validation::array(args, "members", 1000))?
    };
    for member in submissions {
        let Some(capture) = member["evidence_manifest"]["source_capture"]["capture_id"].as_str()
        else {
            continue;
        };
        let attempt = super::id(&member["attempt_id"])?;
        let work = attempts::load(db, project, attempt).await?;
        selected.insert((work.task, attempt.to_owned(), capture.to_owned()));
    }
    Ok(selected.into_iter().collect())
}
async fn requests(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<String>> {
    let mut requests = BTreeSet::new();
    if let Some(request) = args["review_request_id"].as_str() {
        requests.insert(request.to_owned());
    }
    if let Some(attempt) = args["attempt_id"]
        .as_str()
        .or(args["review_attempt_id"].as_str())
    {
        if let Some(request) = attempts::load(db, project, attempt).await?.request {
            requests.insert(request);
        }
    } else if matches!(method, "work_takeover" | "review_prepare_assessment") {
        let reference = args["task_id"].as_str().or(args["key"].as_str());
        if let Some(reference) = reference {
            let ticket = checklist_store_tickets::task_ref(db, project, reference).await?;
            if let Some(attempt) = ticket["active_attempt_id"].as_str()
                && let Some(request) = attempts::load(db, project, attempt).await?.request
            {
                requests.insert(request);
            }
        }
    }
    let requests: Vec<_> = requests.into_iter().collect();

    Ok(requests)
}
struct Selectors<'a> {
    manifest: Option<&'a str>,
    batch: Option<&'a str>,
    triage: Option<&'a str>,
    release: Option<&'a str>,
    transition: Option<&'a str>,
    done: bool,
    target_status: Option<&'a str>,
}
impl<'a> Selectors<'a> {
    fn new(method: &str, args: &'a Value) -> Self {
        let manifest = match method {
            "review_request" => args["target_manifest_id"].as_str(),
            "task_complete" => args["current_manifest_id"].as_str(),
            _ => None,
        };
        let batch = if matches!(method, "batch_claim" | "batch_review_record") {
            args["batch_id"].as_str()
        } else {
            None
        };
        let triage = (method == "review_batch_inputs")
            .then(|| args["triage_id"].as_str())
            .flatten();
        let release = (method == "release_set_complete")
            .then(|| args["release_set"].as_str())
            .flatten();
        let transition = (method == "triage_transition")
            .then(|| args["triage_id"].as_str().or(args["group_id"].as_str()))
            .flatten();
        let done = args["action"].as_str() == Some("complete");
        let target_status = args["target_status_id"].as_str();

        Self {
            manifest,
            batch,
            triage,
            release,
            transition,
            done,
            target_status,
        }
    }
}
async fn selected(
    db: &mut PgConnection,
    project: &str,
    requests: Vec<String>,
    selectors: Selectors<'_>,
) -> Result<Vec<Selection>> {
    let Selectors {
        manifest,
        batch,
        triage,
        release,
        transition,
        done,
        target_status,
    } = selectors;
    let selected: Vec<Selection> = sqlx::query_as(
        "WITH target AS (
            SELECT r.manifest_id FROM checklist.review_requests r
            WHERE r.project_id=$1 AND r.id=ANY($2::text[])
            UNION SELECT $3::text WHERE $3 IS NOT NULL
            UNION SELECT t.current_manifest_id FROM checklist.batch_members b
                JOIN checklist.tickets t ON t.project_id=b.project_id AND t.id=b.task_id
                WHERE b.project_id=$1 AND b.batch_id=$4
            UNION SELECT r.manifest_id FROM checklist.triage_memberships t
                JOIN checklist.review_requests r ON r.project_id=t.project_id AND r.task_id=t.task_id
                WHERE t.project_id=$1 AND t.triage_id=$5 AND t.exited_at IS NULL AND r.state='queued'
            UNION SELECT t.details->'release_hold'->>'manifest_id' FROM checklist.tickets t
                WHERE t.project_id=$1 AND t.details->'release_hold'->>'release_set'=$6
            UNION SELECT t.current_manifest_id FROM checklist.triage_memberships g
                JOIN checklist.tickets t ON t.project_id=g.project_id AND t.id=g.task_id
                WHERE g.project_id=$1 AND g.triage_id=$8 AND g.exited_at IS NULL
                AND ($9 OR EXISTS(SELECT FROM checklist.statuses s WHERE s.project_id=$1
                    AND s.id=$10 AND s.category='done'))
         ) SELECT DISTINCT m.task_id::text,m.attempt_id::text,
                m.details->'evidence'->'source_capture'->>'capture_id' AS capture
           FROM target t JOIN checklist.manifests m ON m.project_id=$1 AND m.id=t.manifest_id
           WHERE m.attempt_id IS NOT NULL AND m.details->'evidence'->'source_capture'->>'format'=$7
           ORDER BY 1,2,3 LIMIT 1001",
    ).bind(project).bind(requests).bind(manifest).bind(batch).bind(triage)
        .bind(release).bind(checklist_store_native::source_capture::FORMAT)
        .bind(transition).bind(done).bind(target_status).fetch_all(db).await?;
    if selected.len() > 1000 {
        return Err(Fault::stale_evidence(
            "source_targets_limit",
            serde_json::json!({"max_source_targets":1000}),
            serde_json::json!({"minimum_source_targets":selected.len()}),
            "Run the operation on fewer source targets.",
        ));
    }
    Ok(selected)
}

pub async fn capture_verified(db: &mut PgConnection, (project, task, attempt, capture): (&str, &str, &str, &str), archives: &Archives) -> bool {
    let target = checklist_store_native::source_capture::CaptureTarget { project, task, attempt, capture };
    checklist_store_native::source_capture::load_record(db, target, archives, false).await.is_ok()
}
