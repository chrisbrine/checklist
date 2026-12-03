use super::*;
pub(super) fn cursors<'a>(
    value: &'a Value,
    candidates: &[&Value],
) -> Result<&'a serde_json::Map<String, Value>> {
    let cursors = value
        .as_object()
        .ok_or_else(|| Fault::code("DIRECTION_CURSOR_REQUIRED"))?;
    let expected: BTreeSet<_> = candidates
        .iter()
        .map(|outcome| id(&outcome["task_id"]))
        .collect::<Result<_>>()?;
    if cursors.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected
        || cursors
            .values()
            .any(|cursor| cursor.as_str().is_none_or(|cursor| cursor.is_empty()))
    {
        return Err(Fault::code("DIRECTION_CURSOR_REQUIRED"));
    }

    Ok(cursors)
}
pub(super) enum Completed {
    Pass(TransactionWork<Value>),
    Blocked(Value),
}
pub(super) async fn member(
    db: &mut PgConnection,
    prepared: &Prepared,
    outcome: &Value,
    task: &str,
    cursor: &Value,
    context: WorkContext<'_>,
) -> Result<Completed> {
    let WorkContext { subject, store } = context;
    let input = json!({"task_id":task,"expected_revision":outcome["task_revision"],
            "current_manifest_id":outcome["target_manifest_id"],"direction_cursor":cursor,
            "accepted_verdict_ids":outcome["accepted_verdict_ids"]});
    let mut member = db.begin().await?;
    match crate::review::complete_member_with_store(
        &mut member,
        &prepared.project,
        &input,
        subject,
        store,
        &prepared.archives,
    )
    .await
    {
        Ok(result) => {
            member.commit().await?;
            Ok(Completed::Pass(result))
        }
        Err(Fault::Rule(code, details)) => {
            member.rollback().await?;
            Ok(Completed::Blocked(
                json!({"task_id":task,"key":outcome["key"],"title":outcome["title"],"code":code,"details":details}),
            ))
        }
        Err(error) => {
            member.rollback().await?;
            Err(error)
        }
    }
}
