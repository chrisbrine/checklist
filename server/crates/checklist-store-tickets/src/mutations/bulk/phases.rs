use super::*;
use checklist_store_core::ticket_batch::resolve_task_ids_many;
use checklist_store_projects::keys::{KeyKind, check_ident, raw_str, resolve_id};

pub(super) struct BatchChecks {
    pub(super) retirement: HashMap<String, &'static str>,
    pub(super) archive_denied: Option<&'static str>,
}

type ResolvedMap = HashMap<String, Result<String, &'static str>>;

pub(super) async fn run(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    (change, original, args, kind, preview): (&Value, Option<&Value>, &Value, &str, bool),
    cache: &mut BatchCache,
    effects: &mut Effects<'_>,
) -> Result<(Vec<Value>, usize), Fault> {
    let (res, tks, checks) =
        preload(db, p, tasks, (change, original, kind), cache, effects).await?;
    let m = Mutation {
        change,
        original,
        args,
        cache,
    };
    let mut rows = preview_rows(db, p, tasks, (&res, &tks, &checks), (&m, kind, effects)).await?;
    let count = rows.iter().filter(|r| r["eligible"] == true).count();
    if !preview {
        if count != rows.len() {
            return Err(Fault::Rule(
                "BULK_CONFLICT",
                json!({"rows":rows,"affected_count":count}),
            ));
        }
        commit(db, p, tasks, &mut rows, (&res, &tks), (&m, effects)).await?;
    }
    Ok((rows, count))
}

/// Check the row shape. Only a Triage edit accepts the preview's membership snapshot.
pub(super) fn validate_selection(tasks: &[Value], membership: bool) -> Result<(), Fault> {
    let mut seen = HashSet::new();
    for t in tasks {
        let obj = t.as_object().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let tid = raw_str("task_id", &t["task_id"])?;
        check_ident("task_id", tid)?;
        let snap = match t.get("expected_membership") {
            None => 0,
            Some(v) if membership && v.as_str().is_some_and(|s| (1..=128).contains(&s.len())) => 1,
            Some(_) => return Err(Fault::code("INVALID_INPUT")),
        };
        let bad_rev = t["expected_revision"].as_i64().is_none_or(|r| r <= 0);
        if obj.len() != 2 + snap || bad_rev || !seen.insert(tid) {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(())
}

async fn load_triage_cache(
    db: &mut PgConnection,
    p: &str,
    (change, orig): (&Value, Option<&Value>),
    ids: &[&str],
    cache: &mut BatchCache,
) -> Result<(), Fault> {
    cache.memberships = memberships_many(db, p, ids).await?;
    if orig.is_none()
        && let Ok(rt) = raw_str("triage_id", &change["triage_id"])
        && let Ok(tid) = resolve_id(db, p, KeyKind::Triage, "triage_id", rt).await
    {
        cache.target_triage = Some(tid);
    }
    Ok(())
}

async fn load_batch_checks(
    db: &mut PgConnection,
    p: &str,
    kind: &str,
    ids: &[&str],
    actor: &Actor,
) -> Result<BatchChecks, Fault> {
    let retirement = if matches!(kind, "archive" | "readiness") {
        checklist_store_retention_effects::retirement_conflicts(db, p, ids).await?
    } else {
        HashMap::new()
    };
    let archive_denied = if kind == "archive" {
        preview::archive_policy_once(db, p, actor).await?
    } else {
        None
    };
    Ok(BatchChecks {
        retirement,
        archive_denied,
    })
}

async fn preload(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    (change, orig, kind): (&Value, Option<&Value>, &str),
    cache: &mut BatchCache,
    effects: &Effects<'_>,
) -> Result<(ResolvedMap, HashMap<String, Value>, BatchChecks), Fault> {
    let raws: Vec<&str> = tasks
        .iter()
        .map(|t| raw_str("task_id", &t["task_id"]))
        .collect::<Result<_, _>>()?;
    let res = resolve_task_ids_many(db, p, &raws).await?;
    let ids: Vec<&str> = res.values().filter_map(|r| r.as_deref().ok()).collect();
    let tks = crate::raw_many(db, p, &ids).await?;
    if kind == "triage" {
        load_triage_cache(db, p, (change, orig), &ids, cache).await?;
    }
    if orig.is_some() {
        cache.progress = progress_many(db, p, &tks).await?;
    }
    let checks = load_batch_checks(db, p, kind, &ids, effects.actor).await?;
    Ok((res, tks, checks))
}

async fn preview_resolved_row(
    db: &mut PgConnection,
    (p, raw): (&str, &str),
    (inp, res, tks, checks): (&Value, &ResolvedMap, &HashMap<String, Value>, &BatchChecks),
    (m, effects): (&Mutation<'_>, &Effects<'_>),
    row: &mut Value,
) -> Result<(), Fault> {
    let task = match res.get(raw) {
        Some(Ok(task)) => task,
        Some(Err(code)) => return Err(Fault::Rule(code, json!({"field": "task_id"}))),
        None => return Err(Fault::Rule("NOT_FOUND", json!({"field": "task_id"}))),
    };
    let before = tks.get(task).ok_or(Error::NotFound)?;
    (row["task_id"], row["key"], row["current_revision"]) = (
        json!(task),
        before["key"].clone(),
        before["revision"].clone(),
    );
    let mut r_inp = inp.clone();
    r_inp["task_id"] = json!(task);
    if m.original.is_none() && m.change["kind"] == "triage" {
        triage::check_snapshot(task, m, inp, row)?;
    }
    preview::check(db, (p, task), (&r_inp, before, checks), (m, effects), row).await
}

async fn preview_rows(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    maps: (&ResolvedMap, &HashMap<String, Value>, &BatchChecks),
    (m, kind, effects): (&Mutation<'_>, &str, &Effects<'_>),
) -> Result<Vec<Value>, Fault> {
    let (mut rows, mut seen) = (Vec::with_capacity(tasks.len()), HashSet::new());
    for (idx, inp) in tasks.iter().enumerate() {
        let raw = raw_str("task_id", &inp["task_id"])?;
        if maps
            .0
            .get(raw)
            .and_then(|r| r.as_deref().ok())
            .is_some_and(|t| !seen.insert(t))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let mut row = json!({"task_id": raw, "eligible": false});
        let args = (inp, maps.0, maps.1, maps.2);
        let r = preview_resolved_row(db, (p, raw), args, (m, effects), &mut row).await;
        match r {
            Ok(()) => row["eligible"] = json!(true),
            Err(Fault::Rule(code, details)) => {
                let (reason, next) = conflicts::row_failure(code, kind, m.original.is_some());
                (row["row"], row["code"]) = (json!(idx), json!(code));
                (row["reason"], row["next_step"]) = (json!(reason), json!(next));
                recovery::copy_details(code, &details, &mut row);
            }
            Err(Fault::Store(e)) => return Err(Fault::Store(e)),
        }
        rows.push(row);
    }
    Ok(rows)
}

type CommitMaps<'a> = (
    &'a HashMap<String, Value>,
    &'a HashMap<String, Vec<Value>>,
    &'a HashMap<String, bool>,
);

async fn commit_one(
    db: &mut PgConnection,
    (p, task, evk): (&str, &str, &str),
    (inp, row): (&Value, &mut Value),
    (tks, bmems, arch): CommitMaps<'_>,
    (m, effects): (&Mutation<'_>, &mut Effects<'_>),
) -> Result<(), Fault> {
    let mut r_inp = inp.clone();
    r_inp["task_id"] = json!(task);
    let before = tks.get(task).ok_or(Error::NotFound)?.clone();
    if before["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    revision(&r_inp, before["revision"].as_i64().ok_or(Error::Conflict)?)?;
    let bt = bmems.get(task).cloned().unwrap_or_default();
    triage::record_before_archived(&bt, arch, row, m);
    let rev = perform(db, p, &r_inp, &before, m, effects).await?;
    (row["task_id"], row["after_revision"]) = (json!(task), json!(rev));
    (row["before"], row["before_triages"]) = (before, json!(bt));
    let pl = json!({"command_id": effects.actor.command_id, "change": m.args.get("changes").cloned().unwrap_or(json!({}))});
    effects
        .events
        .push(effects.actor.event(p, (task, "task"), evk, rev, pl));
    Ok(())
}

async fn attach_after_state(
    db: &mut PgConnection,
    p: &str,
    rows: &mut [Value],
    tids: &[String],
    refs: &[&str],
) -> Result<(), Fault> {
    let after_map = crate::raw_many(db, p, refs).await?;
    let after_prog = progress_many(db, p, &after_map).await?;
    let after_mems = memberships_many(db, p, refs).await?;
    for (row, task) in rows.iter_mut().zip(tids) {
        row["progress"] = json!(after_prog.get(task).ok_or(Error::Conflict)?);
        row["after"] = after_map.get(task).ok_or(Error::NotFound)?.clone();
        row["after_triages"] = json!(after_mems.get(task).cloned().unwrap_or_default());
    }
    Ok(())
}

async fn commit(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    rows: &mut [Value],
    (res, tks): (&ResolvedMap, &HashMap<String, Value>),
    (m, effects): (&Mutation<'_>, &mut Effects<'_>),
) -> Result<(), Fault> {
    let tids: Vec<String> = tasks
        .iter()
        .map(|i| {
            let raw = raw_str("task_id", &i["task_id"])?;
            res.get(raw)
                .and_then(|r| r.as_ref().ok())
                .cloned()
                .ok_or_else(|| Fault::code("NOT_FOUND"))
        })
        .collect::<Result<_, _>>()?;
    let refs: Vec<&str> = tids.iter().map(String::as_str).collect();
    let bmems = if m.change["kind"] == "triage" {
        m.cache.memberships.clone()
    } else {
        memberships_many(db, p, &refs).await?
    };
    let arch = triage::archived_flags(db, p, &bmems, m).await?;
    let (evk, kind) = if m.original.is_some() {
        ("task_bulk_undone", "task_bulk_undo")
    } else {
        ("task_bulk_changed", "task_bulk_edit")
    };
    for ((inp, row), task) in tasks.iter().zip(rows.iter_mut()).zip(&tids) {
        commit_one(
            db,
            (p, task, evk),
            (inp, row),
            (tks, &bmems, &arch),
            (m, effects),
        )
        .await?;
    }
    attach_after_state(db, p, rows, &tids, &refs).await?;
    let pl = json!({"command_id": effects.actor.command_id, "affected_count": rows.len()});
    let mut ev = effects.actor.event(p, (p, "project"), kind, 1, pl);
    (ev.entity_id, ev.entity_revision) = (None, None);
    effects.events.push(ev);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_bulk_task_id_names_field() {
        for bad in ["", "bad\nkey"] {
            let tasks = [json!({"task_id": bad, "expected_revision": 1})];
            let err = validate_selection(&tasks, false).unwrap_err();
            assert!(
                matches!(&err, Fault::Rule("INVALID_INPUT", d) if d == &json!({"field": "task_id"}))
            );
        }
    }
}
