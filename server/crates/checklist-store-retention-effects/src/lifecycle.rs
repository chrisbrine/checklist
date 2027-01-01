use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn closed_policy(db: &mut PgConnection, project: &str) -> Result<ClosedPolicy, Error> {
    let (closed_days, closed_purge_enabled, done_evidence_enabled) = sqlx::query_as(
        "SELECT closed_days,closed_purge_enabled,done_evidence_enabled FROM checklist.projects WHERE id=$1",
    ).bind(project).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    Ok(ClosedPolicy {
        closed_days,
        closed_purge_enabled,
        done_evidence_enabled,
    })
}

/// Invoke after the guarded settings revision write, with the project work
/// fence already held. Ordinary project edits retain the existing values.
pub async fn save_closed_policy(
    db: &mut PgConnection,
    project: &str,
    policy: ClosedPolicy,
) -> Result<(), Error> {
    if !policy.is_valid() {
        return Err(Error::InvalidInput);
    }
    sqlx::query(
        "UPDATE checklist.projects SET closed_days=$2,closed_purge_enabled=$3,done_evidence_enabled=$4 WHERE id=$1",
    ).bind(project).bind(policy.closed_days).bind(policy.closed_purge_enabled)
        .bind(policy.done_evidence_enabled).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.project_cleanup_heads SET planning='{}' WHERE project_id=$1")
        .bind(project)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+($2*interval '24 hours')
         FROM checklist.tickets t WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id)
            AND t.project_id=$1 AND t.closed_at IS NOT NULL AND NOT t.purged
            AND o.bucket_role='managed' AND o.state='available'
            AND o.retain_until IS DISTINCT FROM t.closed_at+($2*interval '24 hours')",
    )
    .bind(project)
    .bind(policy.closed_days)
    .execute(db)
    .await?;
    Ok(())
}

/// Recalculate recoverable object timing in the same transaction that closes
/// or reopens a ticket. 3I invokes this after status and closed_at are set.
pub async fn ticket_status_changed(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+(p.closed_days*interval '24 hours')
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id) AND t.project_id=$1 AND t.id=$2
           AND NOT t.purged AND o.bucket_role='managed' AND o.state='available'
           AND o.retain_until IS DISTINCT FROM t.closed_at+(p.closed_days*interval '24 hours')",
    ).bind(project).bind(task).execute(&mut *db).await?;
    // Preserve the ordinary sweep cursor. The durable queue carries the
    // latest exact wake, including when a prior wake is already leased.
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT gen_random_uuid(),'closed_evidence',gen_random_uuid()::text,$1,$2,'ready',clock_timestamp()
           FROM checklist.tickets t JOIN checklist.statuses s ON (t.project_id,t.status_id)=(s.project_id,s.id)
           JOIN checklist.projects p ON p.id=t.project_id
           WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND p.done_evidence_enabled
             AND s.category IN ('done','completed')",
    ).bind(project).bind(task).execute(db).await?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, sqlx::FromRow)]
pub struct DueTicket {
    pub id: String,
    pub done_evidence: bool,
}

const DUE: &str = concat!(include_str!("closed_tickets.sql"), include_str!("due.sql"));
const LOOKAHEAD: &str = concat!(
    include_str!("closed_tickets.sql"),
    include_str!("purge_scan/lookahead.sql"),
);

pub async fn due_ticket_page(
    db: &mut PgConnection,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<DueTicket>, sqlx::Error> {
    sqlx::query_as::<_, DueTicket>(DUE)
        .bind(project)
        .bind(after)
        .bind(Option::<&str>::None)
        .bind(32_i64)
        .fetch_all(db)
        .await
}

pub async fn purge_lookahead_ids(
    db: &mut PgConnection,
    project: &str,
    lookahead_secs: i64,
    limit: i64,
    after: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(LOOKAHEAD)
        .bind(project)
        .bind(lookahead_secs)
        .bind(limit)
        .bind(after)
        .fetch_all(db)
        .await
}

pub async fn due_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<DueTicket>, sqlx::Error> {
    sqlx::query_as::<_, DueTicket>(DUE)
        .bind(project)
        .bind(Option::<&str>::None)
        .bind(Some(task))
        .bind(1_i64)
        .fetch_optional(db)
        .await
}

/// Batch active claim and source-execution retirement conflicts for a set of tasks (CL-1006).
pub async fn retirement_conflicts(
    db: &mut PgConnection,
    project: &str,
    ids: &[&str],
) -> Result<std::collections::HashMap<String, &'static str>, Error> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(include_str!("retirement_safe_many.sql"))
        .bind(project)
        .bind(ids)
        .fetch_all(db)
        .await?;
    let mut out = std::collections::HashMap::new();
    for (kind, task_id) in rows {
        if kind == "claim" {
            out.insert(task_id, "CLAIM_CONFLICT");
        } else {
            out.entry(task_id).or_insert("SOURCE_EXECUTION_ACTIVE");
        }
    }
    Ok(out)
}

/// Evaluate whether a bulk archive/unarchive/trash/restore action would mutate `task`.
pub fn archive_target_change(
    archived: bool,
    trashed: bool,
    action: &str,
) -> Option<(bool, &'static str, bool)> {
    Some(match action {
        "archive" => (!archived, "target_archived", true),
        "unarchive" => (archived, "target_archived", false),
        "trash" => (!trashed, "target_trashed", true),
        "restore" => (trashed, "target_trashed", false),
        _ => return None,
    })
}
