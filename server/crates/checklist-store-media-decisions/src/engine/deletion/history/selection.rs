use super::*;
pub(super) async fn candidates(
    db: &mut PgConnection,
    project: &str,
    scope: Scope<'_>,
    address: (&str, &str),
    recovery_imports: &[&str],
    limit: i64,
) -> Result<Vec<Candidate>, Fault> {
    let (principal, command) = address;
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
        .fetch_all(&mut *db)
        .await?;
    Ok(candidates)
}
const CANDIDATES: &str = include_str!("candidates.sql");
