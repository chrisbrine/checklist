use super::*;
pub(super) async fn write_item(
    db: &mut PgConnection,
    draft: &Draft<'_>,
    entry: Included,
    auth: &Admission,
) -> Result<(Value, Value), Fault> {
    let round = draft.round;
    let Included {
        item: old,
        target: previous,
        candidates,
        carry,
    } = entry;
    let mut item = new_record(
        media::ITEM,
        round.project(),
        json!({"round_id":round.id(),"title":previous.body["title"],"state":"draft",
            "predecessor_item_id":old.id(),"predecessor_target_id":previous.id()}),
        vec![round.reference(), old.reference()],
        auth,
    );
    let target = new_target(db, draft, &mut item, &previous, &candidates, auth).await?;
    let mut outcome = json!({"source_item_id":old.id(),"item_id":item.id(),"target_id":target.id(),"carried":false});
    carry_decision(
        db,
        draft,
        &mut item,
        &target,
        CarryInput {
            candidates: &candidates,
            prior: carry,
            auth,
        },
        &mut outcome,
    )
    .await?;
    media::insert_record(db, &item, auth.proof).await?;
    item.body["publication_preview"] = target.body.clone();
    item.body["draft_target"] = target.body;
    item.body["disposition"] = json!("pending");
    item.body["task"] = Value::Null;
    Ok((outcome, item.body))
}

async fn new_target(
    db: &mut PgConnection,
    draft: &Draft<'_>,
    item: &mut Record,
    previous: &Record,
    candidates: &[Record],
    auth: &Admission,
) -> Result<Record, Fault> {
    let Draft {
        round,
        definition,
        context,
        signature,
        ..
    } = *draft;
    let mut shape = media::target_preview(media::ShapeInput {
        item_id: item.id(),
        title: string(&previous.body["title"])?,
        metadata: &previous.body["metadata"],
        candidates,
        definition,
        context,
        context_signature: signature,
        references: &previous.body["material_references"],
    })?;
    shape["round_id"] = json!(round.id());
    let mut refs = vec![
        item.reference(),
        context.reference(),
        definition.reference(),
        previous.reference(),
    ];
    refs.extend(candidates.iter().map(Record::reference));
    for field in ["attachment_owner_id", "attachment_reference_ids"] {
        if let Some(value) = previous.body.get(field) {
            shape[field] = value.clone();
        }
    }
    if let Some(owner) = shape["attachment_owner_id"].as_str() {
        refs.push(json!({"type":"storage_job","id":owner}));
    }
    refs.extend(
        array(&shape["attachment_reference_ids"])
            .iter()
            .map(|id| json!({"type":"storage_hold","id":id})),
    );
    for material in array(&shape["material_references"]) {
        refs.push(json!({"type":media::TARGET,"id":material["target_id"],"revision":1}));
        refs.push(json!({"type":DECISION,"id":material["decision_id"],"revision":1}));
    }
    let target = new_record(media::TARGET, round.project(), shape, refs, auth);
    media::insert_record(db, &target, auth.proof).await?;
    // Keep an independent reference to each borrowed object while this draft exists.
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         SELECT object_id,ref_kind,$3,representation,project_id,ticket_id,true FROM checklist.object_references
         WHERE project_id=$1 AND ref_kind='media_item_target' AND ref_id=$2 AND active",
    ).bind(round.project()).bind(previous.id()).bind(target.id()).execute(&mut *db).await?;
    item.body["draft_target_id"] = json!(target.id());
    item.append_reference(&target)?;
    Ok(target)
}
struct CarryInput<'a> {
    candidates: &'a [Record],
    prior: Option<Record>,
    auth: &'a Admission,
}
async fn carry_decision(
    db: &mut PgConnection,
    draft: &Draft<'_>,
    item: &mut Record,
    target: &Record,
    input: CarryInput<'_>,
    outcome: &mut Value,
) -> Result<(), Fault> {
    let round = draft.round;
    let CarryInput {
        candidates,
        prior: carry,
        auth,
    } = input;
    if let Some(prior) = carry {
        if prior.body["review_basis_signature"] == target.body["review_basis_signature"] {
            let fields = carry_fields(draft, item, target, &prior);
            let refs = carry_references(draft, item, target, &prior, candidates);
            let decision = new_record(DECISION, round.project(), fields, refs, auth);
            media::insert_record(db, &decision, auth.proof).await?;
            item.body["last_decision_id"] = json!(decision.id());
            item.append_reference(&decision)?;
            outcome["carried"] = json!(true);
            outcome["decision_id"] = json!(decision.id());
        } else {
            item.body["stale_predecessor_decision_id"] = json!(prior.id());
            item.append_reference(&prior)?;
            outcome["reason"] = json!("basis_changed");
        }
    }
    Ok(())
}
fn carry_fields(draft: &Draft<'_>, item: &Record, target: &Record, prior: &Record) -> Value {
    let Draft {
        round,
        definition,
        context,
        manifest,
        ..
    } = *draft;
    let mut fields = json!({"round_id":round.id(),"item_id":item.id(),"target_id":target.id(),
                "type_revision_id":definition.id(),"context_id":context.id(),"item_revision":item.revision(),
                "carried_from_decision_id":prior.id(),"carried_from_round_id":manifest.body["round_id"],
                "carried_from_manifest_id":manifest.id(),"carry":"explicit_owner_inclusion"});
    for key in [
        "context_signature",
        "content_signature",
        "material_definition_signature",
        "candidate_ids",
        "review_basis_signature",
        "review_basis_base64",
    ] {
        fields[key] = target.body[key].clone();
    }
    for key in [
        "disposition",
        "winner_id",
        "none_fit",
        "not_selected_candidate_ids",
        "selection_outcome",
        "note",
        "no_follow_up_reason",
    ] {
        if let Some(value) = prior.body.get(key) {
            fields[key] = value.clone();
        }
    }
    fields
}
fn carry_references(
    draft: &Draft<'_>,
    item: &Record,
    target: &Record,
    prior: &Record,
    candidates: &[Record],
) -> Vec<Value> {
    let Draft {
        round,
        definition,
        context,
        manifest,
        ..
    } = *draft;
    let mut refs = vec![
        round.reference(),
        item.reference(),
        target.reference(),
        context.reference(),
        definition.reference(),
        prior.reference(),
        manifest.reference(),
        json!({"type":media::ROUND,"id":manifest.body["round_id"]}),
    ];
    refs.extend(candidates.iter().map(Record::reference));
    refs
}
