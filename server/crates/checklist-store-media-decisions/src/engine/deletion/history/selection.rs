use super::*;
pub(super) async fn candidates(
    db: &mut PgConnection,
    (project, receipts): (&str, &ReceiptScan),
    scope: Scope<'_>,
    (principal, command): (&str, &str),
    recovery_imports: &[&str],
    limit: i64,
) -> Result<Vec<Candidate>, Fault> {
    let (principals, commands) = receipts.named();
    let (members, job) = match scope {
        Scope::Prepared(rows) => (Some(sqlx::types::Json(rows)), None),
        Scope::Journal(job) => (None, Some(job)),
    };
    // Legacy events have only a raw identity. Typed events can distinguish
    // records that share that ID. Payload-only event matches use media kinds.
    let candidates = sqlx::query_as::<_, Candidate>(CANDIDATES)
        .bind(project)
        .bind(members)
        .bind(principal)
        .bind(command)
        .bind(recovery_imports)
        .bind(limit)
        .bind(job)
        .bind(principals)
        .bind(commands)
        .fetch_all(&mut *db)
        .await?;
    Ok(candidates)
}
const CANDIDATES: &str = include_str!("candidates.sql");
