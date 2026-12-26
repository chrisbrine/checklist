use crate::{
    clip_chars,
    items_hydrate::{LayoutInfo, clone_reference},
    schema::ManagedSlotBatch,
};
use checklist_domain::protocol::dto::{MediaMissing, MediaOriginal};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) struct ItemFilesInput<'a> {
    pub target_id: &'a str,
    pub target_body: &'a Value,
    pub candidates: &'a [Value],
}

pub(crate) struct ItemFiles {
    pub originals: Vec<MediaOriginal>,
    pub missing: Vec<MediaMissing>,
}

#[derive(sqlx::FromRow)]
struct OriginalRow {
    kind: String,
    target_id: String,
    lookup_key: String,
    reference_id: String,
    attachment_id: Option<String>,
    version: String,
    sha256: String,
    filename: String,
    size: String,
    available: bool,
}

struct SlotAgg {
    order: usize,
    candidate: Option<u32>,
    is_take: bool,
    last_slot_id: String,
    label: String,
}

pub(crate) async fn load_files_batch(
    db: &mut PgConnection,
    project: &str,
    layout: &LayoutInfo,
    items: &[ItemFilesInput<'_>],
) -> Result<Vec<ItemFiles>, Error> {
    let mut batch = ManagedSlotBatch::default();
    let mut h_targets = Vec::new();
    let mut h_ids = Vec::new();
    let mut h_owners = Vec::new();

    for item in items {
        for cand in item.candidates {
            batch.push_slots(item.target_id, &cand["body"]["slots"]);
        }
        collect_held(item, (&mut h_targets, &mut h_ids, &mut h_owners));
    }

    let rows: Vec<OriginalRow> = batch
        .bind_to(sqlx::query_as(include_str!("sql/items_originals.sql")).bind(project))
        .bind(&h_targets)
        .bind(&h_ids)
        .bind(&h_owners)
        .fetch_all(&mut *db)
        .await?;

    let mut managed = HashMap::new();
    let mut held = HashMap::new();
    for row in rows {
        let map = if row.kind == "managed" {
            &mut managed
        } else {
            &mut held
        };
        map.insert((row.target_id.clone(), row.lookup_key.clone()), row);
    }

    Ok(items
        .iter()
        .map(|item| build_item_files(item, layout, &managed, &held))
        .collect())
}

fn collect_held(
    item: &ItemFilesInput<'_>,
    (targets, holds, owners): (&mut Vec<String>, &mut Vec<String>, &mut Vec<String>),
) {
    let owner = item.target_body["attachment_owner_id"]
        .as_str()
        .unwrap_or_default();
    for ref_id in item.target_body["attachment_reference_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        targets.push(item.target_id.to_owned());
        holds.push(ref_id.to_owned());
        owners.push(owner.to_owned());
    }
}

fn aggregate_slots(item: &ItemFilesInput<'_>, layout: &LayoutInfo) -> BTreeMap<String, SlotAgg> {
    let multi = item.candidates.len() > 1;
    let mut map = BTreeMap::new();
    for (c_idx, cand) in item.candidates.iter().enumerate() {
        let place = multi.then_some((c_idx + 1) as u32);
        for (s_idx, slot) in cand["body"]["slots"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            record_slot(
                &mut map,
                layout,
                slot,
                (c_idx + 1) * 1000 + s_idx + 1,
                place,
            );
        }
    }
    map
}

fn record_slot(
    map: &mut BTreeMap<String, SlotAgg>,
    layout: &LayoutInfo,
    slot: &Value,
    order: usize,
    candidate: Option<u32>,
) {
    let Some(fid) = slot["object_id"]
        .as_str()
        .or_else(|| slot["attachment_id"].as_str())
    else {
        return;
    };
    let slot_id = slot["slot_id"].as_str().unwrap_or_default();
    let is_take = layout.primary_slot_id.as_deref() == Some(slot_id);
    let label = layout.label(slot_id);
    if let Some(agg) = map.get_mut(fid) {
        agg.order = agg.order.min(order);
        agg.is_take |= is_take;
        agg.last_slot_id = slot_id.to_owned();
        agg.label = label;
    } else {
        map.insert(
            fid.to_owned(),
            SlotAgg {
                order,
                candidate,
                is_take,
                last_slot_id: slot_id.to_owned(),
                label,
            },
        );
    }
}

struct FileCollector<'a> {
    item: &'a ItemFilesInput<'a>,
    layout: &'a LayoutInfo,
    slots: BTreeMap<String, SlotAgg>,
    seen_keys: BTreeSet<String>,
    seen_objects: BTreeSet<String>,
    ordered: Vec<(usize, MediaOriginal)>,
    missing: Vec<MediaMissing>,
}

impl<'a> FileCollector<'a> {
    fn new(item: &'a ItemFilesInput<'a>, layout: &'a LayoutInfo) -> Self {
        Self {
            slots: aggregate_slots(item, layout),
            item,
            layout,
            seen_keys: BTreeSet::new(),
            seen_objects: BTreeSet::new(),
            ordered: Vec::new(),
            missing: Vec::new(),
        }
    }

    fn collect_held(&mut self, held: &HashMap<(String, String), OriginalRow>) {
        for hold_id in self.item.target_body["attachment_reference_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.add_held_ref(hold_id, held);
        }
    }

    fn add_held_ref(&mut self, hold_id: &str, held: &HashMap<(String, String), OriginalRow>) {
        if !self.seen_keys.insert(format!("hold:{hold_id}")) {
            return;
        }
        let key = (self.item.target_id.to_owned(), hold_id.to_owned());
        let Some(row) = held.get(&key) else {
            let has_primary = self.layout.primary_slot_id.is_some();
            self.missing
                .push(make_missing(None, has_primary, "missing"));
            return;
        };
        self.push_resolved(row.attachment_id.as_deref(), row.available.then_some(row));
    }

    fn collect_managed(&mut self, managed: &HashMap<(String, String), OriginalRow>) {
        let slots = self
            .item
            .candidates
            .iter()
            .flat_map(|c| c["body"]["slots"].as_array().into_iter().flatten());
        for slot in slots {
            self.add_managed_slot(slot, managed);
        }
    }

    fn add_managed_slot(&mut self, slot: &Value, managed: &HashMap<(String, String), OriginalRow>) {
        let Some(oid) = slot["object_id"].as_str() else {
            return;
        };
        if !self.seen_keys.insert(format!("obj:{oid}")) {
            return;
        }
        let key = (self.item.target_id.to_owned(), oid.to_owned());
        self.push_resolved(Some(oid), managed.get(&key));
    }

    fn push_resolved(&mut self, slot_key: Option<&str>, row: Option<&OriginalRow>) {
        let agg = slot_key.and_then(|k| self.slots.get(k));
        let has_primary = self.layout.primary_slot_id.is_some();
        let Some(row) = row else {
            self.missing
                .push(make_missing(agg, has_primary, "unavailable"));
            return;
        };
        if !self.seen_objects.insert(row.reference_id.clone()) {
            return;
        }
        self.ordered.push((
            agg.map_or(usize::MAX, |a| a.order),
            make_original(row, agg, self.layout, has_primary),
        ));
    }

    fn finish(mut self) -> ItemFiles {
        self.ordered.sort_by_key(|(order, _)| *order);
        let originals = self
            .ordered
            .into_iter()
            .take(64)
            .map(|(_, orig)| orig)
            .collect();
        self.missing.truncate(64);
        ItemFiles {
            originals,
            missing: self.missing,
        }
    }
}

fn build_item_files(
    item: &ItemFilesInput<'_>,
    layout: &LayoutInfo,
    managed: &HashMap<(String, String), OriginalRow>,
    held: &HashMap<(String, String), OriginalRow>,
) -> ItemFiles {
    let mut collector = FileCollector::new(item, layout);
    collector.collect_held(held);
    collector.collect_managed(managed);
    collector.finish()
}

fn make_original(
    row: &OriginalRow,
    agg: Option<&SlotAgg>,
    layout: &LayoutInfo,
    has_primary: bool,
) -> MediaOriginal {
    MediaOriginal {
        reference_id: row.reference_id.clone(),
        version: row.version.clone(),
        sha256: row.sha256.clone(),
        filename: clip_chars(&row.filename, 512),
        size: row.size.clone(),
        candidate: agg.and_then(|a| a.candidate),
        reference: agg
            .and_then(|a| layout.reference_slots.get(&a.last_slot_id))
            .map(clone_reference),
        take: has_primary.then(|| agg.is_some_and(|a| a.is_take)),
    }
}

fn make_missing(agg: Option<&SlotAgg>, has_primary: bool, reason: &str) -> MediaMissing {
    MediaMissing {
        candidate: agg.and_then(|a| a.candidate),
        label: agg
            .map(|a| a.label.clone())
            .unwrap_or_else(|| "Original file".to_owned()),
        take: has_primary.then(|| agg.is_some_and(|a| a.is_take)),
        reason: reason.to_owned(),
    }
}
