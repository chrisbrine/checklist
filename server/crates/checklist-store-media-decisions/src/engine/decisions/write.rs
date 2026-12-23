use super::*;
struct DraftDecision {
    fields: Value,
    refs: Vec<Value>,
}
pub(super) async fn decide_entry(
    db: &mut PgConnection,
    write: &DecisionWrite<'_>,
    entry: &Value,
) -> Result<Option<Value>, Fault> {
    let (mut item, target) = entry_basis(db, write, entry).await?;
    let mut draft = references(write, &item, &target);
    apply_choice(db, write, entry, &item, &target, &mut draft).await?;
    if matches!(write.mode, DecisionMode::CheckBulk) {
        return Ok(None);
    }
    persist(db, write, &mut item, draft).await.map(Some)
}
async fn entry_basis(
    db: &mut PgConnection,
    write: &DecisionWrite<'_>,
    entry: &Value,
) -> Result<(Record, Record), Fault> {
    let DecisionWrite {
        method,
        round,
        draft,
        ..
    } = *write;
    let item = item(db, round, &entry["item_id"]).await?;
    exact_revision(entry, &item)?;
    let (target, published) = media::reads::selected_target(db, round, &item).await?;
    if published == draft
        || (method != Method::Withdraw
            && (entry["target_id"] != target.id()
                || entry["review_basis_signature"] != target.body["review_basis_signature"]))
    {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    if target.body["publication_ready"] != true {
        return Err(rule("MEDIA_UNRESOLVED"));
    }
    Ok((item, target))
}
fn references(write: &DecisionWrite<'_>, item: &Record, target: &Record) -> DraftDecision {
    let DecisionWrite {
        round, manifest, ..
    } = *write;
    let fields = decision_fields(round, item, target, manifest);
    let mut refs = vec![round.reference(), item.reference(), target.reference()];
    if let Some(manifest) = manifest {
        refs.push(manifest.reference());
    }
    for (family, field) in [
        (media::DEFINITION, "type_revision_id"),
        (media::CONTEXT, "context_id"),
    ] {
        refs.push(json!({"type":family,"id":fields[field],"revision":1}));
    }
    refs.extend(array(&fields["candidate_ids"]).iter().map(|id| {
        json!({
            "type":media::CANDIDATE,"id":id,"revision":1
        })
    }));
    DraftDecision { fields, refs }
}
async fn apply_choice(
    db: &mut PgConnection,
    write: &DecisionWrite<'_>,
    entry: &Value,
    item: &Record,
    target: &Record,
    draft: &mut DraftDecision,
) -> Result<(), Fault> {
    let DecisionWrite {
        method,
        args,
        round,
        adopted,
        ..
    } = *write;
    let DraftDecision { fields, refs } = draft;
    if method == Method::Withdraw {
        let prior = withdrawal(db, item, target, entry).await?;
        fields["disposition"] = json!("withdrawn");
        fields["selection_outcome"] = json!("unselected");
        fields["withdraws_decision_id"] = json!(prior.id());
    } else {
        let input = if let Some(adopted) = adopted {
            if adopted.body["round_id"] != round.id()
                || adopted.body["item_id"] != item.id()
                || !current_suggestion(adopted, target, round)
            {
                return Err(rule("MEDIA_BASIS_CHANGED"));
            }
            fields["adopted_suggestion_id"] = json!(adopted.id());
            refs.push(adopted.reference());
            &adopted.body
        } else {
            args
        };
        let candidates = fields["candidate_ids"].clone();
        let only = match array(&candidates) {
            [only] if method == Method::Suggest => only.as_str(),
            _ => None,
        };
        let choice = Choice::check(input, entry, array(&candidates), only).map_err(|refused| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field":refused.field,"reason":refused.reason,
                    "item_id":item.id(),"candidate_ids":candidates}),
            )
        })?;
        set_choice(fields, input, choice);
        if method == Method::Suggest {
            let source = args.get("source").map_or(Some("agent"), Value::as_str);
            if !matches!(source, Some("agent" | "check")) {
                return Err(rule("INVALID_INPUT"));
            }
            fields["source"] = json!(source);
        }
    }
    Ok(())
}
async fn persist(
    db: &mut PgConnection,
    write: &DecisionWrite<'_>,
    item: &mut Record,
    draft: DraftDecision,
) -> Result<Value, Fault> {
    let DecisionWrite {
        project,
        method,
        mode,
        auth,
        ..
    } = *write;
    let DraftDecision {
        mut fields,
        mut refs,
    } = draft;
    if let DecisionMode::ApplyBulk { operation, chunk } = mode {
        fields["bulk_operation_id"] = json!(operation.id());
        fields["bulk_chunk_id"] = chunk["id"].clone();
        fields["bulk_command_id"] = chunk["command_id"].clone();
        refs.push(operation.reference());
    }
    let family = if method == Method::Suggest {
        media::SUGGESTION
    } else {
        DECISION
    };
    if family == DECISION
        && let Some(id) = item.body["last_decision_id"].as_str()
    {
        fields["supersedes_decision_id"] = json!(id);
        refs.push(json!({"type":DECISION,"id":id,"revision":1}));
    }
    let record = new_record(family, project, fields, refs, auth);
    media::insert_record(db, &record, auth.proof).await?;
    if family == DECISION {
        item.body["last_decision_id"] = json!(record.id());
        item.append_reference(&record)?;
        media::replace_head(db, item).await?;
    }
    Ok(record.body)
}
