use super::*;
pub(super) async fn delegation(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    scopes: &Scopes,
    offer: &str,
    details: &mut Value,
) -> Result<()> {
    let (inline, payload) = encode_delegation(db, scopes).await?;
    if let Some(inline) = inline {
        details["scopes"] = inline;
    }
    sqlx::query(
            "INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,state,actor,created_at,details,payload_id)
             VALUES ($1,$2,$3,'delegation',1,$4,'offered',$5,statement_timestamp(),$6,$7)",
        ).bind(work.project).bind(offer).bind(work.task).bind(&source.id).bind(&work.actor.principal)
          .bind(&*details).bind(payload).execute(&mut *db).await?;
    details["file_scopes"] = json!(
        scopes
            .files
            .iter()
            .map(|s| json!({"path":s.canonical_path,
            "canonical_key":s.canonical_path,"declared_path":s.declared_path,"access":s.access}))
            .collect::<Vec<_>>()
    );
    details["lane_scopes"] = json!(scopes.lanes);

    Ok(())
}
