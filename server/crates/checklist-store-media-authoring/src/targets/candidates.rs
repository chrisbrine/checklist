use crate::{
    Admission, CANDIDATE, Fault, ITEM, Record, TARGET, array,
    canonical::signature,
    get_record, id, insert_record,
    records::{child, new_record},
    schema::Definition,
    text,
};
use checklist_domain::media_authoring::{MAX_INLINE_TEXT_BYTES, sha256};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

/// The candidates that the caller gives, new or kept, or those of the previous target.
pub(crate) async fn candidates(
    db: &mut PgConnection,
    (item, previous): (&Record, Option<&Record>),
    definition: &Definition<'_>,
    input: Option<&Value>,
    auth: &Admission,
) -> Result<Vec<Record>, Fault> {
    let kept = match previous {
        Some(previous) => target_candidates(db, item, previous).await?,
        None => Vec::new(),
    };
    let Some(input) = input else {
        return Ok(kept);
    };
    let values = input
        .as_array()
        .filter(|values| values.len() <= definition.max_candidates)
        .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
    let mut result = Vec::new();
    for value in values {
        if value.as_object().is_none_or(|obj| obj.len() != 1) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        if let Some(candidate) = value.get("candidate_id") {
            result.push(chosen(db, item, &kept, candidate, &result).await?);
            continue;
        }
        let content = inline_slots(value, definition)?;
        let record = new_record(
            CANDIDATE,
            item.project(),
            json!({"round_id":item.body["round_id"],
            "item_id":item.id(),"content_signature":signature(&content),"slots":content}),
            vec![item.reference()],
            auth,
        );
        insert_record(db, &record, auth.proof).await?;
        result.push(record);
    }
    result.sort_by(|a, b| a.id().cmp(b.id()));
    Ok(result)
}

/// A candidate of the item, or one that its previous target has borrowed, chosen once.
async fn chosen(
    db: &mut PgConnection,
    item: &Record,
    kept: &[Record],
    candidate: &Value,
    result: &[Record],
) -> Result<Record, Fault> {
    let candidate = id(candidate)?;
    if result.iter().any(|chosen| chosen.id() == candidate) {
        return Err(Fault::rule("INVALID_INPUT"));
    }
    if let Some(kept) = kept.iter().find(|kept| kept.id() == candidate) {
        return Ok(kept.clone());
    }
    let candidate = get_record(db, item.project(), CANDIDATE, candidate).await?;
    if candidate.body["item_id"] != item.id() || candidate.body["round_id"] != item.body["round_id"]
    {
        return Err(Fault::rule("FORBIDDEN"));
    }
    Ok(candidate)
}

fn inline_slots(value: &Value, definition: &Definition<'_>) -> Result<Value, Fault> {
    let slots = value["slots"]
        .as_array()
        .filter(|slots| (1..=8).contains(&slots.len()))
        .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
    let mut content = Vec::new();
    let mut seen = BTreeSet::new();
    for slot in slots {
        if slot.as_object().is_none_or(|obj| {
            obj.len() != 2 || !obj.contains_key("slot_id") || !obj.contains_key("text")
        }) {
            return Err(Fault::rule("MEDIA_CAPTURE_REQUIRED"));
        }
        let slot_id = text(&slot["slot_id"], 256)?;
        if !seen.insert(slot_id) || definition.slot_kind(slot_id) != Some("text") {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let text = slot["text"]
            .as_str()
            .filter(|s| s.len() <= MAX_INLINE_TEXT_BYTES)
            .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
        content.push(json!({"slot_id":slot_id,"text":text,"sha256":sha256(text.as_bytes()),"encoding":"utf-8-exact-v1"}));
    }
    content.sort_by(|a, b| a["slot_id"].as_str().cmp(&b["slot_id"].as_str()));
    Ok(Value::Array(content))
}

/// The candidates of a target: those of its item, and those that a successor's item has borrowed.
pub async fn target_candidates(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
) -> Result<Vec<Record>, Fault> {
    let project = item.project();
    if target.project() != project
        || target.body["item_id"] != item.id()
        || target.body["round_id"] != item.body["round_id"]
    {
        return Err(Error::NotFound.into());
    }
    let mut candidates = Vec::new();
    for candidate in array(&target.body["candidate_ids"]) {
        candidates.push(get_record(db, project, CANDIDATE, id(candidate)?).await?);
    }
    prove(db, item, candidates.iter().collect()).await?;
    Ok(candidates)
}

pub fn remaining_borrowed<'a>(item: &Value, mut cands: Vec<&'a Value>) -> Vec<&'a Value> {
    cands.retain(|c| c["item_id"] != item["id"] || c["round_id"] != item["round_id"]);
    cands
}

pub fn check_borrowed_step(
    seen: &mut BTreeSet<String>,
    (old, pred, kept): (&str, &Value, &Value),
    cands: &[&Value],
) -> bool {
    let proven = array(&kept["candidate_ids"]);
    seen.insert(old.to_owned())
        && kept["item_id"] == old
        && kept["round_id"] == pred["round_id"]
        && cands.iter().all(|c| proven.iter().any(|id| *id == c["id"]))
}

async fn prove(db: &mut PgConnection, item: &Record, cands: Vec<&Record>) -> Result<(), Fault> {
    let mut rem: Vec<&Value> = cands.iter().map(|c| &c.body).collect();
    let (mut cur, mut seen) = (item.clone(), BTreeSet::from([item.id().to_owned()]));
    loop {
        rem = remaining_borrowed(&cur.body, rem);
        if rem.is_empty() {
            return Ok(());
        }
        let [old, kept] = ["predecessor_item_id", "predecessor_target_id"]
            .map(|f| cur.body[f].as_str().ok_or(Error::NotFound));
        let (old, kept) = (old?, kept?);
        let kept = child(db, item.project(), TARGET, kept, "item_id", old).await?;
        let pred = get_record(db, item.project(), ITEM, old).await?;
        if !check_borrowed_step(&mut seen, (old, &pred.body, &kept.body), &rem) {
            return Err(Error::NotFound.into());
        }
        cur = pred;
    }
}
