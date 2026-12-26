//! Batched evaluation of retained Draft publication readiness (Finding CL-893 / 882ed2db).

use crate::{examples_manifests::fetch_predecessors, examples_verify::prove_borrowed_loaded};
use checklist_store_core::Error;
use checklist_store_media_authoring::{
    Fault,
    targets::{remaining_borrowed, target_ready_from_values},
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

#[derive(sqlx::FromRow)]
struct DraftBatchRow {
    kind: String,
    round_id: String,
    item_id: String,
    body: Value,
    target_body: Option<Value>,
    def_body: Option<Value>,
}

struct LoadedItem {
    round_id: String,
    item_id: String,
    item_body: Value,
    target_body: Value,
    def_body: Value,
}

pub(crate) async fn evaluate_batch(
    db: &mut PgConnection,
    project: &str,
    pairs: &[(String, String)],
) -> Result<HashMap<(String, String), bool>, Error> {
    if pairs.is_empty() {
        return Ok(HashMap::new());
    }
    let (round_ids, item_ids): (Vec<&str>, Vec<&str>) = pairs
        .iter()
        .map(|(r, i)| (r.as_str(), i.as_str()))
        .unzip();
    let rows: Vec<DraftBatchRow> = sqlx::query_as(include_str!("sql/draft_readiness_batch.sql"))
        .bind(project)
        .bind(&round_ids)
        .bind(&item_ids)
        .fetch_all(&mut *db)
        .await?;
    let (items, candidates) = partition_rows(rows);
    let borrowed = collect_borrowed_seeds(&items, &candidates)?;
    let (pred_items, pred_targets) = load_predecessors(db, project, &borrowed).await?;
    let mut out = HashMap::with_capacity(items.len());
    for item in &items {
        let ready = evaluate_one(item, &candidates, &pred_items, &pred_targets)?;
        out.insert((item.round_id.clone(), item.item_id.clone()), ready);
    }
    Ok(out)
}

fn partition_rows(rows: Vec<DraftBatchRow>) -> (Vec<LoadedItem>, HashMap<String, Value>) {
    let mut items = Vec::new();
    let mut candidates = HashMap::new();
    for row in rows {
        if row.kind != "item" {
            candidates.insert(row.item_id, row.body);
            continue;
        }
        if let (Some(target_body), Some(def_body)) = (row.target_body, row.def_body) {
            items.push(LoadedItem {
                round_id: row.round_id,
                item_id: row.item_id,
                item_body: row.body,
                target_body,
                def_body,
            });
        }
    }
    (items, candidates)
}

fn collect_borrowed_seeds(
    items: &[LoadedItem],
    candidates: &HashMap<String, Value>,
) -> Result<Vec<(String, String)>, Error> {
    let mut seen = BTreeSet::new();
    let mut seeds = Vec::new();
    for item in items {
        let cands = resolve_candidates(item, candidates)?;
        if remaining_borrowed(&item.item_body, cands).is_empty() {
            continue;
        }
        if let (Some(pi), Some(pt)) = (
            item.item_body["predecessor_item_id"].as_str(),
            item.item_body["predecessor_target_id"].as_str(),
        ) && seen.insert((pi.to_owned(), pt.to_owned()))
        {
            seeds.push((pi.to_owned(), pt.to_owned()));
        }
    }
    Ok(seeds)
}

async fn load_predecessors(
    db: &mut PgConnection,
    project: &str,
    seeds: &[(String, String)],
) -> Result<(HashMap<String, Value>, HashMap<String, Value>), Error> {
    if seeds.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let (s_items, s_targets): (Vec<String>, Vec<String>) = seeds.iter().cloned().unzip();
    fetch_predecessors(db, project, &s_items, &s_targets).await
}

fn resolve_candidates<'a>(
    item: &LoadedItem,
    candidates: &'a HashMap<String, Value>,
) -> Result<Vec<&'a Value>, Error> {
    if item.target_body["item_id"] != item.item_id || item.target_body["round_id"] != item.round_id
    {
        return Err(Error::NotFound);
    }
    let mut out = Vec::new();
    for val in item.target_body["candidate_ids"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let cid = val.as_str().ok_or(Error::Conflict)?;
        out.push(candidates.get(cid).ok_or(Error::NotFound)?);
    }
    Ok(out)
}

fn evaluate_one(
    item: &LoadedItem,
    candidates: &HashMap<String, Value>,
    pred_items: &HashMap<String, Value>,
    pred_targets: &HashMap<String, Value>,
) -> Result<bool, Error> {
    if item.def_body["schema"]["layout"]["review_in_draft"] != true {
        return Ok(false);
    }
    let cands = resolve_candidates(item, candidates)?;
    if !prove_borrowed_loaded(&item.item_body, &cands, pred_items, pred_targets) {
        return Err(Error::NotFound);
    }
    target_ready_from_values(&item.def_body, &item.target_body, &cands).map_err(|fault| match fault
    {
        Fault::Auth(error) => error.into(),
        Fault::Rule(_, _) => Error::Conflict,
    })
}
