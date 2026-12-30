use super::*;

fn check_refresh_limit(len: usize) -> Result<(), Fault> {
    if len >= 4096 {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    Ok(())
}

pub(super) async fn refresh_manifest(
    db: &mut PgConnection,
    round: &Record,
    definition: &Record,
    context: &Record,
    sources: &[Record],
    auth: &Admission,
) -> Result<(Record, Vec<String>), Fault> {
    let old = get(
        db,
        round.project(),
        media::MANIFEST,
        &round.body["manifest_id"],
    )
    .await?;
    let mut pairs = Vec::new();
    let mut affected = Vec::new();
    let mut page = 0;
    while let Some(members) = media::manifest::manifest_member_page(db, &old, page).await? {
        for member in members {
            check_refresh_limit(pairs.len())?;
            let pair = refresh_member(
                db,
                Refresh {
                    round,
                    definition,
                    context,
                    sources,
                    auth,
                },
                &member,
                &mut affected,
            )
            .await?;
            pairs.push(pair);
        }
        page += 1;
    }
    let pairs = pairs.iter().map(|(i, t)| (i, t)).collect::<Vec<_>>();
    let mut fields = build_manifest(round, definition, context, &pairs)?;
    let refs = fields["record_references"]
        .take()
        .as_array()
        .cloned()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    let manifest = new_record(media::MANIFEST, round.project(), fields, refs, auth);
    media::insert_record(db, &manifest, auth.proof).await?;
    Ok((manifest, affected))
}

struct Refresh<'a> {
    round: &'a Record,
    definition: &'a Record,
    context: &'a Record,
    sources: &'a [Record],
    auth: &'a Admission,
}
async fn refresh_member(
    db: &mut PgConnection,
    refresh: Refresh<'_>,
    member: &Value,
    affected: &mut Vec<String>,
) -> Result<(Record, Record), Fault> {
    let Refresh {
        round,
        definition,
        context,
        sources,
        auth,
    } = refresh;
    let mut item = item(db, round, &member["item_id"]).await?;
    let previous = get(db, round.project(), media::TARGET, &member["target_id"]).await?;
    let candidates = media::targets::target_candidates(db, &item, &previous).await?;
    let mut signatures = sources
        .iter()
        .filter(|s| covers(&s.body, round, Some(item.id())))
        .map(|s| string(&s.body["signature"]))
        .collect::<Result<Vec<_>, _>>()?;
    signatures.sort_unstable();
    let shape = media::target_shape(media::ShapeInput {
        item_id: item.id(),
        title: string(&previous.body["title"])?,
        metadata: &previous.body["metadata"],
        candidates: &candidates,
        definition,
        context,
        context_signature: &media::canonical::signature(&json!(signatures)),
        references: &previous.body["material_references"],
    })?;
    if shape["publication_ready"] != true {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    if shape["review_basis_signature"] != previous.body["review_basis_signature"] {
        affected.push(item.id().to_owned());
    }
    let target = media::targets::save_target(db, &item, shape, Some(&previous), auth).await?;
    sqlx::query(
                "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
                 SELECT object_id,ref_kind,$3,representation,project_id,ticket_id,true FROM checklist.object_references
                 WHERE project_id=$1 AND ref_kind='media_item_target' AND ref_id=$2 AND active",
            ).bind(round.project()).bind(previous.id()).bind(target.id()).execute(&mut *db).await?;
    if item.body["draft_target_id"] == previous.id() {
        item.body["draft_target_id"] = json!(target.id());
    }
    item.append_reference(&target)?;
    media::replace_head(db, &mut item).await?;
    Ok((item, target))
}
