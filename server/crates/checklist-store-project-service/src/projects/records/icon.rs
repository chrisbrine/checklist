use super::*;

pub struct ProjectIcon<'a> {
    pub object: Uuid,
    pub version: i64,
    pub sha256: &'a str,
    pub size: (u32, u32),
}

pub fn icon_upload(args: &Value) -> Result<Uuid, Fault> {
    let fields = args.as_object().ok_or(Error::InvalidInput)?;
    if !fields
        .keys()
        .all(|key| matches!(key.as_str(), "expected_revision" | "staged_upload"))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let upload = args["staged_upload"].as_str().ok_or(Error::InvalidInput)?;
    Uuid::parse_str(upload).map_err(|_| Fault::code("INVALID_INPUT"))
}

pub(in crate::projects) async fn save_icon(
    db: &mut PgConnection,
    pid: &str,
    current: &Value,
    icon: ProjectIcon<'_>,
    actor: &Actor,
) -> Result<TransactionWork<Terminal>, Fault> {
    link(db, pid, icon.object).await?;
    let asset = json!({"id":icon.object, "object_id":icon.object, "object_version":icon.version,
        "sha256":icon.sha256, "width":icon.size.0, "height":icon.size.1, "availability":"available",
        "fallback_symbol":current["icon"].as_str().unwrap_or("folder"), "label":current["name"]});
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,updated_at=statement_timestamp(),
           details=(details-'icon_path') || jsonb_build_object('icon_asset',$2::jsonb)
         WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(pid)
    .bind(asset)
    .fetch_one(&mut *db)
    .await?;
    let updated = project(db, pid).await?;
    let mut work = TransactionWork::new(Terminal::Success(receipt_payload(db, updated).await?));
    work.events.push(actor.event(
        pid,
        (pid, "project"),
        "project_icon_imported",
        revision,
        json!({"icon_asset_id":icon.object,"origin":actor.origin()}),
    ));
    Ok(work)
}

async fn link(db: &mut PgConnection, project: &str, object: Uuid) -> Result<(), Fault> {
    retire_icon_reference(db, project).await?;
    let inserted = sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,'project',$2,'icon',$2,NULL,true)
         ON CONFLICT(object_id,ref_kind,ref_id,representation) DO NOTHING",
    )
    .bind(object)
    .bind(project)
    .execute(db)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Fault::code("SOURCE_CHANGED"));
    }
    Ok(())
}
