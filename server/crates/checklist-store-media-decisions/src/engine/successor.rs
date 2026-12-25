mod preparation;
mod write;
use super::{
    Admission, DECISION, Fault, Record, array, get, media, new_record, observe, round, rule, string,
};
use checklist_domain::media_decisions::text;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use write::write_item;

struct Included {
    item: Record,
    target: Record,
    candidates: Vec<Record>,
    carry: Option<Record>,
}

pub async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let (source, manifest) = source_manifest(db, project, args, auth).await?;
    let included = preparation::included(db, project, &source, args).await?;
    let Successor {
        round,
        review_type,
        definition,
        context,
        signature,
        title: round_title,
    } = preparation::new_round(db, project, args, &source, &manifest, auth).await?;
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

struct Successor {
    round: Record,
    review_type: Record,
    definition: Record,
    context: Record,
    signature: String,
    title: String,
}

async fn source_manifest(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<(Record, Record), Fault> {
    let source = round(db, project, &json!({"round_id":args["source_round_id"]})).await?;
    let (id, state) = (&source.body["manifest_id"], source.body["state"].as_str());
    if !matches!(state, Some("open" | "closed")) || !id.is_string() {
        return Err(no_successor(state, id));
    }
    observe(db, args, &source, auth, false).await?;
    let manifest = get(db, project, media::MANIFEST, id).await?;
    let digest = &manifest.body["digest"];
    let named = args["manifest_id"] == *id && args["manifest_digest"] == *digest;
    if !named || manifest.body["round_id"] != source.id() {
        let current = json!({"current_manifest_id":id,"current_manifest_digest":digest});
        return Err(Fault::Rule("MEDIA_MANIFEST_CHANGED", current));
    }
    Ok((source, manifest))
}

fn no_successor(state: Option<&str>, manifest: &Value) -> Fault {
    let step = match state {
        Some("draft") => "Publish this Draft with media_round_publish, or change it as it is.",
        _ => "Create a new round with media_round_create and add its files with media intake.",
    };
    let details = json!({"state":state,"manifest_id":manifest,"allowed_states":["open","closed"],"next_step":step});
    Fault::Rule("MEDIA_ROUND_NO_SUCCESSOR", details)
}
