use checklist_store_core::Error;
use checklist_store_core::ticket_batch::{
    DraftBatchRow, DraftMap, decode_draft_batch_rows, split_predecessor_rows,
    target_candidate_values,
};
use checklist_store_media_authoring::{
    Fault,
    targets::{check_borrowed_step, remaining_borrowed, target_ready_from_values},
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Share the native evaluator with browser readers within their scoped transaction.
pub const DRAFT_READINESS: checklist_store_core::DraftReadiness =
    |db, project, round, item| Box::pin(retained_draft_ready(db, project, round, item));

type DraftInput<'a> = (
    (String, String),
    &'a Value,
    &'a Value,
    &'a Value,
    Option<Vec<&'a Value>>,
);
type DraftInputs<'a> = (Vec<DraftInput<'a>>, BTreeSet<(&'a str, &'a str)>);

pub(super) async fn retained_draft_ready(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    item: &str,
) -> Result<bool, Error> {
    retained_drafts_ready_batch(db, project, &[(round, item)])
        .await?
        .remove(&(round.to_owned(), item.to_owned()))
        .ok_or(Error::NotFound)
}

pub(super) async fn ready_by_project(
    db: &mut PgConnection,
    rows: &[(&str, &str, &str)],
) -> Result<HashMap<(String, String, String), bool>, Error> {
    let mut by_proj: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for &(p, r, i) in rows {
        by_proj.entry(p).or_default().push((r, i));
    }
    let mut out = HashMap::with_capacity(rows.len());
    for (p, pairs) in by_proj {
        let batch = retained_drafts_ready_batch(db, p, &pairs).await?;
        out.extend(
            batch
                .into_iter()
                .map(|((r, i), ok)| ((p.to_owned(), r, i), ok)),
        );
    }
    Ok(out)
}

fn collect_draft_inputs<'a>(
    pairs: &[(&str, &str)],
    drafts: &'a DraftMap,
    cands: &'a HashMap<String, Value>,
) -> Result<DraftInputs<'a>, Error> {
    let (mut seeds, mut resolved) = (BTreeSet::new(), Vec::with_capacity(pairs.len()));
    for &(r, i) in pairs {
        let key = (r.to_owned(), i.to_owned());
        let (item, tgt, def) = drafts.get(&key).ok_or(Error::NotFound)?;
        if def["schema"]["layout"]["review_in_draft"] != true {
            resolved.push((key, item, tgt, def, None));
            continue;
        }
        let list = target_candidate_values(r, i, tgt, cands)?;
        let pred = item["predecessor_item_id"]
            .as_str()
            .zip(item["predecessor_target_id"].as_str());
        if !remaining_borrowed(item, list.clone()).is_empty()
            && let Some(seed) = pred
        {
            seeds.insert(seed);
        }
        resolved.push((key, item, tgt, def, Some(list)));
    }
    Ok((resolved, seeds))
}

fn eval_draft_ready(
    (_, item, tgt, def, list): DraftInput<'_>,
    p_items: &HashMap<String, Value>,
    p_tgts: &HashMap<String, Value>,
) -> Result<bool, Error> {
    let Some(list) = list else {
        return Ok(false);
    };
    if !borrowed_lineage_valid(item, &list, p_items, p_tgts) {
        return Err(Error::NotFound);
    }
    target_ready_from_values(def, tgt, &list).map_err(|f| match f {
        Fault::Auth(e) => e.into(),
        Fault::Rule(_, _) => Error::Conflict,
    })
}

pub(super) async fn retained_drafts_ready_batch(
    db: &mut PgConnection,
    project: &str,
    pairs: &[(&str, &str)],
) -> Result<HashMap<(String, String), bool>, Error> {
    if pairs.is_empty() {
        return Ok(HashMap::new());
    }
    let (rounds, items): (Vec<&str>, Vec<&str>) = pairs.iter().copied().unzip();
    let sql =
        include_str!("../../../checklist-store-media-browser/src/sql/draft_readiness_batch.sql");
    let raw: Vec<DraftBatchRow> = sqlx::query_as(sql)
        .bind(project)
        .bind(&rounds)
        .bind(&items)
        .fetch_all(&mut *db)
        .await?;
    let (drafts, cands) = decode_draft_batch_rows(raw);
    let (resolved, seeds) = collect_draft_inputs(pairs, &drafts, &cands)?;
    let (p_items, p_tgts) = fetch_predecessors(db, project, seeds).await?;
    resolved
        .into_iter()
        .map(|inp| Ok((inp.0.clone(), eval_draft_ready(inp, &p_items, &p_tgts)?)))
        .collect()
}

async fn fetch_predecessors(
    db: &mut PgConnection,
    project: &str,
    seeds: BTreeSet<(&str, &str)>,
) -> Result<(HashMap<String, Value>, HashMap<String, Value>), Error> {
    if seeds.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let (si, st): (Vec<&str>, Vec<&str>) = seeds.into_iter().unzip();
    let sql =
        include_str!("../../../checklist-store-media-browser/src/sql/examples_predecessors.sql");
    let rows: Vec<(String, String, Value)> = sqlx::query_as(sql)
        .bind(project)
        .bind(&si)
        .bind(&st)
        .fetch_all(&mut *db)
        .await?;
    Ok(split_predecessor_rows(rows))
}

fn borrowed_lineage_valid(
    root: &Value,
    cands: &[&Value],
    items: &HashMap<String, Value>,
    tgts: &HashMap<String, Value>,
) -> bool {
    let Some(id) = root["id"].as_str() else {
        return false;
    };
    let (mut node, mut seen, mut pending) = (root, BTreeSet::from([id.to_owned()]), cands.to_vec());
    while !{
        pending = remaining_borrowed(node, pending);
        pending.is_empty()
    } {
        let pair = node["predecessor_item_id"]
            .as_str()
            .zip(node["predecessor_target_id"].as_str());
        let Some((pi, pt)) = pair else {
            return false;
        };
        let Some((pred, kept)) = items.get(pi).zip(tgts.get(pt)) else {
            return false;
        };
        if !check_borrowed_step(&mut seen, (pi, pred, kept), &pending) {
            return false;
        }
        node = pred;
    }
    true
}
