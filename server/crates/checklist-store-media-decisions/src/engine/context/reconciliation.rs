use super::*;

pub(super) async fn reconcile(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let mut round = round(db, project, args).await?;
    observe(db, args, &round, auth, true).await?;
    let action = args["action"]
        .as_str()
        .filter(|s| matches!(*s, "keep" | "migrate"))
        .ok_or_else(|| rule("MEDIA_CONTEXT_CHANGED"))?;
    let reason = text(&args["reason"], 4000).map_err(rule)?;
    let ids = array(&round.body["attention_ids"]);
    if ids.is_empty() || args["attention_ids"] != round.body["attention_ids"] {
        return Err(rule("MEDIA_CONTEXT_CHANGED"));
    }
    let inputs = load_attention(db, project, &round, action, ids).await?;
    let snapshot = make_snapshot(db, project, &round, &inputs, auth).await?;
    let prior_manifest = round.body["manifest_id"].clone();
    let mut affected = Vec::new();
    if prior_manifest.is_string() {
        let result = refresh_manifest(
            db,
            &round,
            &inputs.definition,
            &snapshot,
            &inputs.sources,
            auth,
        )
        .await?;
        affected = result.1;
        round.body["manifest_id"] = json!(result.0.id());
        round.append_reference(&result.0)?;
    }
    finish(
        db,
        auth,
        round,
        inputs,
        snapshot,
        Outcome {
            project: project.to_owned(),
            prior_manifest,
            affected,
            action: action.to_owned(),
            reason: reason.to_owned(),
        },
    )
    .await
}

struct Inputs {
    previous: Record,
    definition: Record,
    sources: Vec<Record>,
    attention: Vec<Record>,
}
struct Outcome {
    project: String,
    prior_manifest: Value,
    affected: Vec<String>,
    action: String,
    reason: String,
}
async fn load_attention(
    db: &mut PgConnection,
    project: &str,
    round: &Record,
    action: &str,
    ids: &[Value],
) -> Result<Inputs, Fault> {
    let mut attention = Vec::new();
    let previous = get(db, project, media::CONTEXT, &round.body["context_id"]).await?;
    let mut definition = get(
        db,
        project,
        media::DEFINITION,
        &round.body["type_revision_id"],
    )
    .await?;
    let mut sources = Vec::new();
    for source in array(&previous.body["source_ids"]) {
        sources.push(get(db, project, media::CONTEXT, source).await?);
    }
    for id in ids {
        let row = get(db, project, media::ATTENTION, id).await?;
        if row.body["state"] != "pending" || row.body["round_id"] != round.id() {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
        if action == "migrate" {
            migrate_attention(db, project, round, &row, &mut definition, &mut sources).await?;
        }
        attention.push(row);
    }
    Ok(Inputs {
        previous,
        definition,
        sources,
        attention,
    })
}
async fn migrate_attention(
    db: &mut PgConnection,
    project: &str,
    round: &Record,
    row: &Record,
    definition: &mut Record,
    sources: &mut Vec<Record>,
) -> Result<(), Fault> {
    if row.body["proposed_type_revision_id"].is_string() {
        *definition = get(
            db,
            project,
            media::DEFINITION,
            &row.body["proposed_type_revision_id"],
        )
        .await?;
        if definition.body["type_id"] != round.body["type_id"] {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
    } else {
        let source = get(db, project, media::CONTEXT, &row.body["source_id"]).await?;
        let replacement = &source.body;
        if !matches!(
            replacement["kind"].as_str(),
            Some("project_approval" | "instruction")
        ) {
            return Err(rule("CANONICAL_RECORD_INVALID"));
        }
        sources.retain(|old| {
            old.body["kind"] != replacement["kind"]
                || (replacement["kind"] == "instruction"
                    && old.body["instruction_id"] != replacement["instruction_id"])
        });
        if covers(replacement, round, None) {
            sources.push(source);
        }
    }
    Ok(())
}
async fn make_snapshot(
    db: &mut PgConnection,
    project: &str,
    round: &Record,
    inputs: &Inputs,
    auth: &Admission,
) -> Result<Record, Fault> {
    let Inputs {
        previous,
        definition,
        sources,
        ..
    } = inputs;
    let signatures = sources
        .iter()
        .map(|s| string(&s.body["signature"]))
        .collect::<Result<Vec<_>, _>>()?;
    let mut refs = vec![
        round.reference(),
        definition.reference(),
        previous.reference(),
    ];
    refs.extend(sources.iter().map(Record::reference));
    let snapshot = new_record(
        media::CONTEXT,
        project,
        json!({
            "kind":"snapshot","round_id":round.id(),"type_id":round.body["type_id"],
            "type_revision_id":definition.id(),"source_ids":sources.iter().map(Record::id).collect::<Vec<_>>(),
            "signature":media::canonical::signature(&json!(signatures)),
        }),
        refs,
        auth,
    );
    media::insert_record(db, &snapshot, auth.proof).await?;
    Ok(snapshot)
}
async fn finish(
    db: &mut PgConnection,
    auth: &Admission,
    mut round: Record,
    inputs: Inputs,
    snapshot: Record,
    outcome: Outcome,
) -> Result<Value, Fault> {
    let Inputs {
        previous,
        definition,
        attention,
        ..
    } = inputs;
    let Outcome {
        project,
        prior_manifest,
        affected,
        action,
        reason,
    } = outcome;
    let mut refs = vec![
        round.reference(),
        previous.reference(),
        snapshot.reference(),
        definition.reference(),
    ];
    refs.extend(attention.iter().map(Record::reference));
    let receipt = new_record(
        RECONCILIATION,
        &project,
        json!({
            "round_id":round.id(),"previous_manifest_id":prior_manifest.as_str().unwrap_or_default(),
            "manifest_id":round.body["manifest_id"].as_str().unwrap_or_default(),"action":action,"reason":reason,
            "attention_ids":round.body["attention_ids"],"affected_item_ids":affected,
            "previous_context_id":previous.id(),"context_id":snapshot.id(),"type_revision_id":definition.id()
        }),
        refs,
        auth,
    );
    media::insert_record(db, &receipt, auth.proof).await?;
    for mut row in attention {
        row.body["state"] = json!("reconciled");
        row.body["reconciliation_id"] = json!(receipt.id());
        row.append_reference(&receipt)?;
        media::replace_head(db, &mut row).await?;
    }
    round.body["context_id"] = json!(snapshot.id());
    round.body["type_revision_id"] = json!(definition.id());
    round.body["attention_ids"] = json!([]);
    for r in [&receipt, &snapshot, &definition] {
        round.append_reference(r)?;
    }
    media::replace_head(db, &mut round).await?;
    round.body["observed_context_token"] = json!(media::rounds::token(db, &round, auth).await?);
    round.body["reconciliation"] = receipt.body;
    Ok(round.body)
}
