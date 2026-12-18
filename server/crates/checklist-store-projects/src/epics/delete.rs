use super::*;
pub async fn delete(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let begin = Instant::now();
    let eid = id(&args["epic_id"])?;
    let epic = get(db, p, eid).await?;
    let rev = epic["revision"].as_i64().ok_or(Error::Conflict)?;
    revision(args, rev)?;
    require_empty(db, p, eid, &epic, begin).await?;
    let (history, min_occurred, max_occurred) =
        proven_history(db, p, eid, &epic, rev, begin).await?;
    let targets = proven_references(db, p, eid, &history, begin).await?;
    delete_history_events(
        db,
        p,
        eid,
        history.len(),
        (&min_occurred, &max_occurred),
        begin,
    )
    .await?;
    deadline(db, begin).await?;
    sqlx::query("DELETE FROM checklist.epics WHERE project_id=$1 AND id=$2")
        .bind(p)
        .bind(eid)
        .execute(&mut *db)
        .await?;
    deadline(db, begin).await?;
    sqlx::query("INSERT INTO checklist.retired_epic_targets(target) SELECT unnest($1::text[])")
        .bind(targets)
        .execute(&mut *db)
        .await?;
    deadline(db, begin).await?;
    sqlx::query("SET LOCAL statement_timeout=0")
        .execute(&mut *db)
        .await?;
    let display = actor.display(db, p).await?;
    let result = json!({"deleted":true,"epic_id":eid,"key":epic["key"],"name":epic["name"],
        "expected_revision":rev,"origin":actor.origin(),"actor":actor.principal,"actor_display":display});
    events.push(actor.event(p, (p, "project"), EPIC_DELETED, rev, result.clone()));
    Ok(result)
}

/// Whether a deletion attempt spent its 250 ms proof budget (the check in `deadline`, or the
/// statement or lock timeout set from it) rather than disproving anything (CL-702).
pub fn proof_budget_spent(result: &CommandResult) -> bool {
    match result {
        Err(Fault::Rule(_, details)) => details["reason"] == SPENT_BUDGET,
        Err(Fault::Store(error)) => matches!(error.sqlstate(), Some("55P03" | "57014")),
        Ok(_) => false,
    }
}
const SPENT_BUDGET: &str = "reference_budget_exceeded";

// Each statement gets only the unspent part of the same proof budget.
async fn deadline(db: &mut PgConnection, begin: Instant) -> Result<(), Fault> {
    let millis = 250_i128 - begin.elapsed().as_millis() as i128;
    if millis <= 0 {
        let reason = json!({"reason": SPENT_BUDGET});
        return Err(Fault::Rule("EPIC_HISTORY_UNPROVEN", reason));
    }
    sqlx::query("SELECT set_config('statement_timeout',$1,true)")
        .bind(format!("{millis}ms"))
        .execute(db)
        .await?;
    Ok(())
}
async fn delete_history_events(
    db: &mut PgConnection,
    p: &str,
    eid: &str,
    expected: usize,
    bounds: (&str, &str),
    begin: Instant,
) -> Result<(), Fault> {
    deadline(db, begin).await?;
    let deleted: Vec<Option<String>> = sqlx::query_scalar(
        "DELETE FROM checklist.events
         WHERE project_id=$1 AND entity_id=$2
           AND occurred_at>=$3::timestamptz AND occurred_at<=$4::timestamptz
         RETURNING entity_kind",
    )
    .bind(p)
    .bind(eid)
    .bind(bounds.0)
    .bind(bounds.1)
    .fetch_all(&mut *db)
    .await?;
    if deleted.len() != expected {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    checklist_store_events::decrement_event_counts(db, p, &deleted).await?;
    Ok(())
}
async fn require_empty(
    db: &mut PgConnection,
    p: &str,
    eid: &str,
    epic: &Value,
    begin: Instant,
) -> Result<(), Fault> {
    deadline(db, begin).await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND epic_id=$2)",
    )
    .bind(p)
    .bind(eid)
    .fetch_one(&mut *db)
    .await?;
    if current
        || epic["task_ids"].as_array().is_some_and(|a| !a.is_empty())
        || epic["members"].as_array().is_some_and(|a| !a.is_empty())
    {
        return Err(Fault::code("EPIC_HAS_TICKETS"));
    }
    Ok(())
}
async fn proven_history(
    db: &mut PgConnection,
    p: &str,
    eid: &str,
    epic: &Value,
    rev: i64,
    begin: Instant,
) -> Result<(Vec<(String, String)>, String, String), Fault> {
    deadline(db, begin).await?;
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "WITH limited AS (
            SELECT id, kind, seq, occurred_at FROM checklist.events
            WHERE project_id=$1 AND entity_id=$2 ORDER BY seq LIMIT 10001
        )
        SELECT id::text, kind, min(occurred_at) OVER ()::text, max(occurred_at) OVER ()::text
        FROM limited ORDER BY seq",
    )
    .bind(p)
    .bind(eid)
    .fetch_all(&mut *db)
    .await?;
    if rows.len() > 10000 {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    let bounds = rows
        .first()
        .map(|(_, _, min_at, max_at)| (min_at.clone(), max_at.clone()));
    let history: Vec<(String, String)> = rows
        .into_iter()
        .map(|(id, kind, _, _)| (id, kind))
        .collect();
    if epic["has_held_ticket"] == true
        || history
            .iter()
            .any(|(_, kind)| kind.starts_with("epic_member_") || kind == "epic_task_moved_out")
    {
        return Err(Fault::code("EPIC_HELD_TICKETS"));
    }
    if history.len() as i64 != rev
        || history
            .iter()
            .filter(|(_, kind)| kind == "epic_created")
            .count()
            != 1
        || history
            .iter()
            .any(|(_, kind)| !matches!(kind.as_str(), "epic_created" | "group_edited"))
    {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    let (min_occurred, max_occurred) =
        bounds.ok_or_else(|| Fault::code("EPIC_HISTORY_UNPROVEN"))?;
    Ok((history, min_occurred, max_occurred))
}
async fn proven_references<'a>(
    db: &mut PgConnection,
    p: &str,
    eid: &'a str,
    history: &'a [(String, String)],
    begin: Instant,
) -> Result<Vec<&'a str>, Fault> {
    let history_ids: Vec<_> = history.iter().map(|(id, _)| id.as_str()).collect();
    let mut targets = history_ids.clone();
    targets.push(eid);
    deadline(db, begin).await?;
    let (unproven, referenced): (bool,bool) = sqlx::query_as("SELECT
        EXISTS(SELECT 1 FROM checklist.epic_unproven_sources),
        EXISTS(SELECT 1 FROM checklist.epic_incoming_refs
            WHERE target=ANY($3::text[]) AND NOT (source_project_id IS NOT DISTINCT FROM $1::text AND
              ((source_kind='record' AND source_id=$2) OR (source_kind='event' AND source_id=ANY($4::text[])))))")
        .bind(p).bind(eid).bind(&targets).bind(&history_ids).fetch_one(&mut *db).await?;
    if unproven {
        return Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
    }
    if referenced {
        return Err(Fault::code("EPIC_REFERENCED"));
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_spent_budget_repeats_the_proof() {
        let budget = Fault::Rule("EPIC_HISTORY_UNPROVEN", json!({"reason": SPENT_BUDGET}));
        assert!(
            proof_budget_spent(&Err(budget)),
            "the deadline refusal repeats"
        );
        let unproved = Err(Fault::code("EPIC_HISTORY_UNPROVEN"));
        assert!(!proof_budget_spent(&unproved), "unproved history is final");
        assert!(!proof_budget_spent(&Err(Fault::code("EPIC_HELD_TICKETS"))));
        assert!(!proof_budget_spent(&Err(Fault::Store(Error::Conflict))));
        assert!(!proof_budget_spent(&Ok(json!({"deleted": true}))));
    }
}
