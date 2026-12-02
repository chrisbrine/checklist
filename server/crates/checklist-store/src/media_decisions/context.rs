use super::{
    Admission, Fault, Method, Record, array, get, item, media, new_record, observe, round, rule,
    string,
};
use checklist_domain::media_decisions::{entity, text};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

const RECONCILIATION: &str = "media_context_reconciliation";
const MAX_CONTEXT_ROUNDS: i64 = 4096;

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    if method == Method::ContextApprove {
        approve(db, project, args, auth).await
    } else {
        reconcile(db, project, args, auth).await
    }
}

async fn approve(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let kind = args["kind"].as_str().ok_or_else(|| rule("INVALID_INPUT"))?;
    let mut refs = Vec::new();
    let mut affected = BTreeSet::new();
    let mut supersedes = None;
    let mut body = if kind == "project" {
        let (rev, details): (i64, Value) = sqlx::query_as(
            "SELECT revision::bigint,details::jsonb FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_one(&mut *db)
        .await?;
        if args["expected_project_revision"] != rev {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":rev}),
            ));
        }
        let pins = array(&details["pinned_decisions"])
            .iter()
            .filter(|pin| {
                pin["origin"] == "human_ui"
                    && array(&pin["task_kinds"]).is_empty()
                    && array(&pin["tag_ids"]).is_empty()
            })
            .collect::<Vec<_>>();
        let approved = json!({"brief":details["brief"].as_str().unwrap_or(""),
            "brief_revision":details["brief_revision"].as_u64().unwrap_or_default(),"pinned_decisions":pins});
        let signature = media::canonical::signature(&approved);
        let latest: Option<String> = sqlx::query_scalar("SELECT id::text FROM checklist.media_records
            WHERE project_id=$1 AND family='media_review_context' AND details->>'kind'='project_approval'
            ORDER BY storage_order DESC LIMIT 1").bind(project).fetch_optional(&mut *db).await?;
        if let Some(id) = latest {
            let prior = media::get_record(db, project, media::CONTEXT, &id).await?;
            if prior.body["signature"] == signature {
                return Ok(prior.body);
            }
        } else if pins.is_empty() && approved["brief"] == "" {
            return Ok(json!({"state":"unchanged","approved_context":approved}));
        }
        refs.push(json!({"type":"project","id":project}));
        json!({"kind":"project_approval","project_revision":rev,"approved_context":approved,"signature":signature})
    } else if matches!(kind, "rubric" | "direction") {
        let mut fields = json!({"kind":"instruction","instruction_kind":kind,
            "body":text(&args["body"], 16000).map_err(rule)?});
        if let Some(id) = args.get("type_id") {
            let definition = get(db, project, media::TYPE, id).await?;
            refs.push(definition.reference());
            fields["type_id"] = id.clone();
        }
        if args.get("round_id").is_some() {
            let round = round(db, project, args).await?;
            if fields["type_id"].is_string() && fields["type_id"] != round.body["type_id"] {
                return Err(rule("INVALID_INPUT"));
            }
            fields["type_id"] = round.body["type_id"].clone();
            fields["round_id"] = json!(round.id());
            refs.push(round.reference());
        }
        if args.get("item_ids").is_some() && !args["item_ids"].is_array() {
            return Err(rule("INVALID_INPUT"));
        }
        let mut items = BTreeSet::new();
        for id in array(&args["item_ids"]) {
            if !items.insert(entity(id).map_err(rule)?) || items.len() > 200 {
                return Err(rule("INVALID_INPUT"));
            }
            let selected = get(db, project, media::ITEM, id).await?;
            let round = round(db, project, &selected.body).await?;
            if !covers(&fields, &round, None) {
                return Err(rule("INVALID_INPUT"));
            }
            affected.insert(round.id().to_owned());
            refs.push(selected.reference());
        }
        fields["item_ids"] = json!(array(&args["item_ids"]));
        fields["signature"] = json!(media::canonical::signature(&fields));
        if let Some(id) = args.get("supersedes_id") {
            let prior = get(db, project, media::CONTEXT, id).await?;
            let used: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.media_records
                WHERE project_id=$1 AND family='media_review_context' AND details->>'supersedes_id'=$2)")
                .bind(project).bind(prior.id()).fetch_one(&mut *db).await?;
            if used || prior.body["kind"] != "instruction" {
                return Err(rule("REVISION_CONFLICT"));
            }
            fields["supersedes_id"] = json!(prior.id());
            fields["instruction_id"] = prior.body["instruction_id"].clone();
            refs.push(prior.reference());
            for old in array(&prior.body["item_ids"]) {
                let old = get(db, project, media::ITEM, old).await?;
                affected.insert(string(&old.body["round_id"])?.into());
            }
            supersedes = Some(prior);
        } else {
            fields["instruction_id"] = json!(Uuid::new_v4());
        }
        fields
    } else {
        return Err(rule("INVALID_INPUT"));
    };
    body["approval_scope"] = json!(if kind == "project" {
        "project"
    } else {
        "instruction"
    });
    let source = new_record(media::CONTEXT, project, body, refs, auth);
    media::insert_record(db, &source, auth.proof).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_round'
         AND state IN ('draft','open') ORDER BY id LIMIT $2",
    )
    .bind(project)
    .bind(MAX_CONTEXT_ROUNDS + 1)
    .fetch_all(&mut *db)
    .await?;
    if ids.len() as i64 > MAX_CONTEXT_ROUNDS {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    for id in ids {
        let mut round = media::get_record(db, project, media::ROUND, &id).await?;
        let round_wide = |source: &Record| {
            array(&source.body["item_ids"]).is_empty() && covers(&source.body, &round, None)
        };
        if !affected.contains(round.id())
            && !round_wide(&source)
            && !supersedes.as_ref().is_some_and(round_wide)
        {
            continue;
        }
        let attention = new_record(
            media::ATTENTION,
            project,
            json!({"round_id":round.id(),"state":"pending","source_id":source.id()}),
            vec![round.reference(), source.reference()],
            auth,
        );
        media::insert_record(db, &attention, auth.proof).await?;
        let mut ids = array(&round.body["attention_ids"]).to_vec();
        ids.push(json!(attention.id()));
        round.body["attention_ids"] = json!(ids);
        round.append_reference(&attention)?;
        media::replace_head(db, &mut round).await?;
    }
    Ok(source.body)
}

fn covers(source: &Value, round: &Record, item: Option<&str>) -> bool {
    (!source["type_id"].is_string() || source["type_id"] == round.body["type_id"])
        && (!source["round_id"].is_string() || source["round_id"] == round.id())
        && item.is_none_or(|item| {
            array(&source["item_ids"]).is_empty()
                || array(&source["item_ids"]).iter().any(|id| id == item)
        })
}

async fn reconcile(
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
            if row.body["proposed_type_revision_id"].is_string() {
                definition = get(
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
                if covers(replacement, &round, None) {
                    sources.push(source);
                }
            }
        }
        attention.push(row);
    }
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
    let prior_manifest = round.body["manifest_id"].clone();
    let mut affected = Vec::new();
    if prior_manifest.is_string() {
        let result = refresh_manifest(db, &round, &definition, &snapshot, &sources, auth).await?;
        affected = result.1;
        round.body["manifest_id"] = json!(result.0.id());
        round.append_reference(&result.0)?;
    }
    let mut refs = vec![
        round.reference(),
        previous.reference(),
        snapshot.reference(),
        definition.reference(),
    ];
    refs.extend(attention.iter().map(Record::reference));
    let receipt = new_record(
        RECONCILIATION,
        project,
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

async fn refresh_manifest(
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
            if pairs.len() >= 4096 {
                return Err(rule("CLEANUP_INVENTORY_LIMIT"));
            }
            let mut item = item(db, round, &member["item_id"]).await?;
            let previous = get(db, round.project(), media::TARGET, &member["target_id"]).await?;
            let candidates = super::successor::target_candidates(db, &item, &previous).await?;
            let mut signatures = sources
                .iter()
                .filter(|s| covers(&s.body, round, Some(item.id())))
                .map(|s| string(&s.body["signature"]))
                .collect::<Result<Vec<_>, _>>()?;
            signatures.sort_unstable();
            let mut shape = media::target_shape(media::ShapeInput {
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
            shape["round_id"] = json!(round.id());
            let mut refs = vec![
                item.reference(),
                context.reference(),
                definition.reference(),
                previous.reference(),
            ];
            refs.extend(candidates.iter().map(Record::reference));
            let target = new_record(media::TARGET, round.project(), shape, refs, auth);
            media::insert_record(db, &target, auth.proof).await?;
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
            pairs.push((item, target));
        }
        page += 1;
    }
    let pairs = pairs.iter().map(|(i, t)| (i, t)).collect::<Vec<_>>();
    let mut fields = media::build_manifest(round, definition, context, &pairs)?;
    let refs = fields["record_references"]
        .take()
        .as_array()
        .cloned()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    let manifest = new_record(media::MANIFEST, round.project(), fields, refs, auth);
    media::insert_record(db, &manifest, auth.proof).await?;
    Ok((manifest, affected))
}
