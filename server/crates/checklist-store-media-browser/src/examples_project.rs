use crate::{
    clip_chars,
    examples_verify::RootCandidate,
    items_hydrate::{LayoutInfo, PAGE_TEXT_CHARS, clone_reference, project_texts},
    schema::ManagedSlotBatch,
};
use checklist_domain::protocol::dto::{MediaExample, MediaOriginal};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

#[derive(sqlx::FromRow)]
struct OrigRow {
    target_id: String,
    reference_id: String,
    version: String,
    sha256: String,
    filename: String,
    size: String,
}

pub(crate) struct VerifiedOriginal {
    pub reference_id: String,
    pub version: String,
    pub sha256: String,
    pub filename: String,
    pub size: String,
}

pub(crate) fn project_example(
    project: &str,
    root: &RootCandidate,
    winner: &Value,
    originals_map: &HashMap<(String, String), VerifiedOriginal>,
) -> Result<Option<Value>, Error> {
    let schema = root.schema.as_ref().unwrap_or(&Value::Null);
    let layout = LayoutInfo::from_schema(schema);
    let Some(originals) = collect_winner_originals(&root.target_id, winner, &layout, originals_map)
    else {
        return Ok(None);
    };
    let wrapped = [json!({"id": winner["id"], "body": winner})];
    let texts = project_texts(&wrapped, &layout, Some(PAGE_TEXT_CHARS));
    if originals.is_empty() && texts.is_empty() {
        return Ok(None);
    }
    let dto = MediaExample {
        id: root.decision_id.clone(),
        project_id: project.to_owned(),
        round_id: root.source_body["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        item_id: root.item_body["id"].as_str().unwrap_or_default().to_owned(),
        target_id: root.target_id.clone(),
        title: clip_chars(root.target_body["title"].as_str().unwrap_or_default(), 512),
        round_title: clip_chars(root.source_body["title"].as_str().unwrap_or_default(), 512),
        source_name: clip_chars(
            winner["source_name"].as_str().unwrap_or("Captured text"),
            512,
        ),
        decided_at: root.decision_body["created_at"]
            .as_str()
            .unwrap_or(&root.decision_created_at)
            .to_owned(),
        originals,
        texts,
    };
    Ok(Some(
        serde_json::to_value(dto).map_err(|_| Error::Conflict)?,
    ))
}

fn collect_winner_originals(
    target_id: &str,
    winner: &Value,
    layout: &LayoutInfo,
    originals_map: &HashMap<(String, String), VerifiedOriginal>,
) -> Option<Vec<MediaOriginal>> {
    let has_primary = layout.primary_slot_id.is_some();
    let mut originals = Vec::new();
    let mut seen = BTreeSet::new();
    for slot in winner["slots"].as_array().into_iter().flatten() {
        let Some(oid) = slot["object_id"].as_str() else {
            continue;
        };
        if !seen.insert(oid.to_owned()) {
            continue;
        }
        let orig = originals_map.get(&(target_id.to_owned(), oid.to_owned()))?;
        let slot_id = slot["slot_id"].as_str().unwrap_or_default();
        originals.push(MediaOriginal {
            reference_id: orig.reference_id.clone(),
            version: orig.version.clone(),
            sha256: orig.sha256.clone(),
            filename: clip_chars(&orig.filename, 512),
            size: orig.size.clone(),
            candidate: None,
            reference: layout.reference_slots.get(slot_id).map(clone_reference),
            take: has_primary.then(|| layout.primary_slot_id.as_deref() == Some(slot_id)),
        });
        if originals.len() >= 64 {
            break;
        }
    }
    Some(originals)
}

pub(crate) async fn load_originals(
    db: &mut PgConnection,
    project: &str,
    items: &[(&RootCandidate, Vec<&Value>, &Value)],
) -> Result<HashMap<(String, String), VerifiedOriginal>, Error> {
    let mut batch = ManagedSlotBatch::default();
    for (root, cands, _) in items {
        for cand in cands {
            batch.push_slots(&root.target_id, &cand["slots"]);
        }
    }
    let rows: Vec<OrigRow> = batch
        .bind_to(sqlx::query_as(include_str!("sql/examples_originals.sql")).bind(project))
        .fetch_all(&mut *db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                (r.target_id, r.reference_id.clone()),
                VerifiedOriginal {
                    reference_id: r.reference_id,
                    version: r.version,
                    sha256: r.sha256,
                    filename: r.filename,
                    size: r.size,
                },
            )
        })
        .collect())
}

pub(crate) fn all_managed_originals_present(
    target_id: &str,
    cands: &[&Value],
    originals: &HashMap<(String, String), VerifiedOriginal>,
) -> bool {
    cands.iter().all(|cand| {
        cand["slots"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|slot| slot["object_id"].as_str())
            .all(|oid| originals.contains_key(&(target_id.to_owned(), oid.to_owned())))
    })
}
