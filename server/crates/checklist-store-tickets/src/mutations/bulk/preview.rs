use super::*;
use phases::BatchChecks;

pub(super) async fn archive_policy_once(
    db: &mut PgConnection,
    p: &str,
    actor: &Actor,
) -> Result<Option<&'static str>, Error> {
    match operation::check_archive_policy(db, p, actor).await {
        Ok(()) => Ok(None),
        Err(Fault::Rule(code, _)) => Ok(Some(code)),
        Err(Fault::Store(e)) => Err(e),
    }
}

pub(super) fn check_retirement_cached(
    tid: &str,
    task: &Value,
    checks: &BatchChecks,
) -> Result<(), Fault> {
    if crate::has_work(task) || checks.retirement.get(tid) == Some(&"CLAIM_CONFLICT") {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if let Some(&code) = checks.retirement.get(tid) {
        return Err(Fault::code(code));
    }
    Ok(())
}

pub(super) async fn check(
    db: &mut PgConnection,
    (p, tid): (&str, &str),
    (inp, before, checks): (&Value, &Value, &BatchChecks),
    (m, effects): (&Mutation<'_>, &Effects<'_>),
    row: &mut Value,
) -> Result<(), Fault> {
    if before["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    match m.change["kind"].as_str().ok_or(Error::InvalidInput)? {
        kind @ ("status" | "readiness" | "archive") => {
            let (call, comp, is_undo) = prepare_row_call(db, (p, tid), inp, before, m).await?;
            match kind {
                "status" => preview_status(db, p, before, (call, &comp, is_undo), row).await,
                "readiness" => readiness::preview(tid, before, checks, &comp, row),
                _ => preview_archive(tid, before, checks, &comp, row),
            }
        }
        _ => {
            let mut sp = db.begin().await?;
            let mut pv = Effects {
                events: &mut Vec::new(),
                ..*effects
            };
            let res = perform(&mut sp, p, inp, before, m, &mut pv).await;
            sp.rollback().await?;
            res.map(|_| ())
        }
    }
}

async fn prepare_row_call(
    db: &mut PgConnection,
    (p, tid): (&str, &str),
    inp: &Value,
    task: &Value,
    m: &Mutation<'_>,
) -> Result<(Value, Value, bool), Fault> {
    revision(inp, task["revision"].as_i64().ok_or(Error::Conflict)?)?;
    if crate::has_work(task) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let (mut call, mut comp) = (inp.clone(), m.change.clone());
    let is_undo = operation::prepare_undo(db, (p, tid), task, m, &mut call, &mut comp)
        .await?
        .is_some();
    Ok((call, comp, is_undo))
}

async fn preview_status(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    (mut call, comp, is_undo): (Value, &Value, bool),
    row: &mut Value,
) -> Result<(), Fault> {
    if !is_undo {
        call["action"] = comp["action"].clone();
        if let Some(r) = comp.get("reason") {
            call["reason"] = r.clone();
        }
    }
    let v = validate_transition(db, p, task, &call, is_undo).await?;
    (row["would_change"], row["target_status_id"]) = (
        json!(task["status_id"] != v.target["id"]),
        v.target["id"].clone(),
    );
    (row["target_status"], row["target_status_category"]) =
        (v.target["name"].clone(), json!(v.category));
    Ok(())
}

fn preview_archive(
    tid: &str,
    task: &Value,
    checks: &BatchChecks,
    comp: &Value,
    row: &mut Value,
) -> Result<(), Fault> {
    if let Some(code) = checks.archive_denied {
        return Err(Fault::code(code));
    }
    check_retirement_cached(tid, task, checks)?;
    let action = comp["action"].as_str().unwrap_or("archive");
    let (arch, trash) = (task["archived"] == true, task["trashed"] == true);
    let (wc, f, val) =
        checklist_store_retention_effects::archive_target_change(arch, trash, action)
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    (row["would_change"], row[f]) = (json!(wc), json!(val));
    Ok(())
}
