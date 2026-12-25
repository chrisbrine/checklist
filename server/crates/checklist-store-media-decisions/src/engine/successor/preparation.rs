use super::*;
pub(super) async fn included(
    db: &mut PgConnection,
    project: &str,
    source: &Record,
    args: &Value,
) -> Result<Vec<Included>, Fault> {
    let mut included = Vec::new();
    for entry in array(&args["items"]) {
        let item = get(db, project, media::ITEM, &entry["item_id"]).await?;
        if item.body["round_id"] != source.id() {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let (target, published) = media::reads::selected_target(db, source, &item).await?;
        if !published {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let carry = carry_record(db, project, source, &item, &target, entry).await?;
        let candidates = media::targets::target_candidates(db, &item, &target).await?;
        included.push(Included {
            item,
            target,
            candidates,
            carry,
        });
    }

    Ok(included)
}
async fn carry_record(
    db: &mut PgConnection,
    project: &str,
    source: &Record,
    item: &Record,
    target: &Record,
    entry: &Value,
) -> Result<Option<Record>, Fault> {
    let carry = if let Some(id) = entry.get("carry_decision_id") {
        if !id.is_string() || *id != item.body["last_decision_id"] {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let decision = get(db, project, DECISION, id).await?;
        if decision.body["round_id"] != source.id()
            || decision.body["item_id"] != item.id()
            || decision.body["disposition"] == "withdrawn"
            || decision.body["review_basis_signature"] != target.body["review_basis_signature"]
            || decision.body["candidate_ids"] != target.body["candidate_ids"]
        {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        Some(decision)
    } else {
        None
    };
    Ok(carry)
}
pub(super) async fn new_round(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    source: &Record,
    manifest: &Record,
    auth: &Admission,
) -> Result<Successor, Fault> {
    let review_type = get(db, project, media::TYPE, &source.body["type_id"]).await?;
    if review_type.body["state"] == "retired" {
        return Err(rule("MEDIA_TYPE_RETIRED"));
    }
    let definition_id = if review_type.body["adopted_revision_id"].is_string() {
        &review_type.body["adopted_revision_id"]
    } else {
        &review_type.body["draft_revision_id"]
    };
    let definition = get(db, project, media::DEFINITION, definition_id).await?;
    if definition.body["type_id"] != review_type.id() {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    let round_title = text(&args["title"], 2000).map_err(rule)?;
    let mut round = new_record(
        media::ROUND,
        project,
        json!({"type_id":review_type.id(),"title":round_title,"state":"draft",
            "type_revision_id":definition.id(),"attention_ids":[],
            "predecessor_round_id":source.id(),"predecessor_manifest_id":manifest.id()}),
        vec![
            review_type.reference(),
            definition.reference(),
            source.reference(),
            manifest.reference(),
        ],
        auth,
    );
    let (context, signature) = current_context(db, &round, &definition, auth).await?;
    round.body["context_id"] = json!(context.id());
    round.append_reference(&context)?;
    media::insert_record(db, &context, auth.proof).await?;
    media::insert_record(db, &round, auth.proof).await?;

    Ok(Successor {
        round,
        review_type,
        definition,
        context,
        signature,
        title: round_title.to_owned(),
    })
}
