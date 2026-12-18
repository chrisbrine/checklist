use super::*;

pub(super) struct ReferenceHolds {
    pub(super) object_ids: Vec<String>,
    pub(super) held: HashSet<String>,
    pub(super) unproved: bool,
}
pub(super) async fn holds(
    db: &mut PgConnection,
    project: &str,
    scope: &ByteScope<'_>,
    rows: &[InventoryRow],
    sources: &[String],
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<ReferenceHolds, Fault> {
    let archive = matches!(scope, ByteScope::Archive);
    let object_ids: Vec<_> = rows
        .iter()
        .map(|row| row.target.object_id.to_string())
        .collect();
    let mut targets = HashSet::new();
    for (row, object_id) in rows.iter().zip(&object_ids) {
        if row.target.reason.is_none() {
            targets.extend([object_id.as_str(), row.object_key.as_str()]);
            if archive {
                targets.extend(row.target.attachment_id.as_deref());
            }
        }
    }
    let mut held = HashSet::new();
    let unproved = match preview_refs::large_records(
        db,
        &targets,
        earlier,
        |source_project, source, _, matches| {
            if source_project != project || !sources.contains(&source) {
                held.extend(matches.into_iter().map(str::to_owned));
            }
            Ok(())
        },
    )
    .await
    {
        Ok(()) => false,
        Err(Fault::Rule("PURGE_LIMIT", _)) => true,
        Err(error) => return Err(error),
    };
    preview_refs::matches(
        db,
        &targets,
        earlier,
        |source_project, source_id| {
            source_project == project
                && matches!(scope, ByteScope::Ticket(Some(own)) if own.previews.contains(source_id))
        },
        |_, _, _, matches| {
            held.extend(matches.into_iter().map(str::to_owned));
            Ok(())
        },
    )
    .await?;
    Ok(ReferenceHolds {
        object_ids,
        held,
        unproved,
    })
}
