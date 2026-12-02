use super::{
    Admission, DECISION, Fault, Record, array, get, media, new_record, observe, rule, string,
};
use checklist_domain::media_decisions::text;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

struct Included {
    item: Record,
    target: Record,
    candidates: Vec<Record>,
    carry: Option<Record>,
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let source = get(db, project, media::ROUND, &args["source_round_id"]).await?;
    if matches!(
        source.body["state"].as_str(),
        Some("deleting" | "tombstone")
    ) {
        return Err(rule("NOT_FOUND"));
    }
    observe(db, args, &source, auth, false).await?;
    if !matches!(source.body["state"].as_str(), Some("open" | "closed"))
        || !source.body["manifest_id"].is_string()
        || args["manifest_id"] != source.body["manifest_id"]
    {
        return Err(rule("MEDIA_MANIFEST_CHANGED"));
    }
    let manifest = get(db, project, media::MANIFEST, &source.body["manifest_id"]).await?;
    if manifest.body["round_id"] != source.id()
        || args["manifest_digest"] != manifest.body["digest"]
    {
        return Err(rule("MEDIA_MANIFEST_CHANGED"));
    }

    let mut included = Vec::new();
    for entry in array(&args["items"]) {
        let item = get(db, project, media::ITEM, &entry["item_id"]).await?;
        if item.body["round_id"] != source.id() {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let (target, published) = media::reads::selected_target(db, &source, &item).await?;
        if !published {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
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
        let candidates = target_candidates(db, &item, &target).await?;
        included.push(Included {
            item,
            target,
            candidates,
            carry,
        });
    }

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

    let draft = Draft {
        round: &round,
        manifest: &manifest,
        definition: &definition,
        context: &context,
        signature: &signature,
    };
    let mut outcomes = Vec::with_capacity(included.len());
    let mut items = Vec::new();
    for entry in included {
        let (outcome, row) = write_item(db, &draft, entry, auth).await?;
        outcomes.push(outcome);
        if auth.owner {
            items.push(row);
        }
    }
    let mut result = if auth.owner {
        let mut body = round.body.clone();
        body["observed_context_token"] = json!(media::rounds::token(db, &round, auth).await?);
        body["context"] = context.body;
        body["manifest"] = json!({});
        body["items"] = json!(items);
        body["attention"] = json!([]);
        body
    } else {
        json!({"id":round.id(),"project_id":project,"type_id":review_type.id(),
            "title":round_title,"state":"draft","revision":round.revision(),
            "predecessor_round_id":source.id(),"predecessor_manifest_id":manifest.id()})
    };
    result["task"] = Value::Null;
    result["successor"] = json!({"source_round_id":source.id(),"items":outcomes});
    Ok(result)
}

async fn current_context(
    db: &mut PgConnection,
    round: &Record,
    definition: &Record,
    auth: &Admission,
) -> Result<(Record, String), Fault> {
    // Select the latest revision of each instruction before testing its scope.
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records
         WHERE project_id=$1 AND family='media_review_context' AND
           (id=(SELECT id FROM checklist.media_records WHERE project_id=$1 AND family='media_review_context'
                  AND details->>'kind'='project_approval' ORDER BY storage_order DESC LIMIT 1)
             OR (id IN (SELECT DISTINCT ON (details->>'instruction_id') id FROM checklist.media_records
                          WHERE project_id=$1 AND family='media_review_context' AND details->>'kind'='instruction'
                          ORDER BY details->>'instruction_id',storage_order DESC)
                 AND (type_id IS NULL OR type_id=$2) AND (round_id IS NULL OR round_id=$3)))
         ORDER BY (details->>'kind'='project_approval') DESC,id",
    )
    .bind(round.project())
    .bind(string(&round.body["type_id"])?)
    .bind(round.id())
    .fetch_all(&mut *db)
    .await?;
    let mut refs = vec![round.reference(), definition.reference()];
    let mut all = Vec::new();
    let mut effective = Vec::new();
    for id in &ids {
        let source = media::get_record(db, round.project(), media::CONTEXT, id).await?;
        let signature = string(&source.body["signature"])?.to_owned();
        if array(&source.body["item_ids"]).is_empty() {
            effective.push(signature.clone());
        }
        all.push(signature);
        refs.push(source.reference());
    }
    effective.sort_unstable();
    let context = new_record(
        media::CONTEXT,
        round.project(),
        json!({"kind":"snapshot","round_id":round.id(),"type_id":round.body["type_id"],
            "type_revision_id":definition.id(),"source_ids":ids,"signature":media::canonical::signature(&json!(all))}),
        refs,
        auth,
    );
    Ok((context, media::canonical::signature(&json!(effective))))
}

struct Draft<'a> {
    round: &'a Record,
    manifest: &'a Record,
    definition: &'a Record,
    context: &'a Record,
    signature: &'a str,
}

async fn write_item(
    db: &mut PgConnection,
    draft: &Draft<'_>,
    entry: Included,
    auth: &Admission,
) -> Result<(Value, Value), Fault> {
    let Draft {
        round,
        manifest,
        definition,
        context,
        signature,
    } = *draft;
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
    let mut shape = media::target_preview(media::ShapeInput {
        item_id: item.id(),
        title: string(&previous.body["title"])?,
        metadata: &previous.body["metadata"],
        candidates: &candidates,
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
    let mut outcome = json!({"source_item_id":old.id(),"item_id":item.id(),"target_id":target.id(),"carried":false});
    if let Some(prior) = carry {
        if prior.body["review_basis_signature"] == target.body["review_basis_signature"] {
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
    media::insert_record(db, &item, auth.proof).await?;
    item.body["publication_preview"] = target.body.clone();
    item.body["draft_target"] = target.body;
    item.body["disposition"] = json!("pending");
    item.body["task"] = Value::Null;
    Ok((outcome, item.body))
}

/// Resolve only candidates owned by the item or proved by its exact retained predecessor target.
/// Repeat the proof when a predecessor itself used candidates from an earlier round.
pub async fn target_candidates(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
) -> Result<Vec<Record>, Fault> {
    if target.project() != item.project()
        || target.body["item_id"] != item.id()
        || target.body["round_id"] != item.body["round_id"]
    {
        return Err(rule("NOT_FOUND"));
    }
    let mut candidates = Vec::new();
    for id in array(&target.body["candidate_ids"]) {
        candidates.push(get(db, item.project(), media::CANDIDATE, id).await?);
    }
    let owns = |item: &Record, candidate: &Record| {
        candidate.body["item_id"] == item.id()
            && candidate.body["round_id"] == item.body["round_id"]
    };
    let mut borrowed = candidates
        .iter()
        .filter(|candidate| !owns(item, candidate))
        .collect::<Vec<_>>();
    let mut current = item.clone();
    let mut seen = BTreeSet::from([item.id().to_owned()]);
    while !borrowed.is_empty() {
        if !current.body["predecessor_item_id"].is_string()
            || !current.body["predecessor_target_id"].is_string()
        {
            return Err(rule("NOT_FOUND"));
        }
        let predecessor = get(
            db,
            item.project(),
            media::ITEM,
            &current.body["predecessor_item_id"],
        )
        .await?;
        let proof = get(
            db,
            item.project(),
            media::TARGET,
            &current.body["predecessor_target_id"],
        )
        .await?;
        if !seen.insert(predecessor.id().to_owned())
            || proof.body["item_id"] != predecessor.id()
            || proof.body["round_id"] != predecessor.body["round_id"]
            || borrowed.iter().any(|candidate| {
                !array(&proof.body["candidate_ids"])
                    .iter()
                    .any(|id| id == candidate.id())
            })
        {
            return Err(rule("NOT_FOUND"));
        }
        borrowed.retain(|candidate| !owns(&predecessor, candidate));
        current = predecessor;
    }
    Ok(candidates)
}
