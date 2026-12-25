use super::{MEDIA_FILTER_BYTES, id_valid};
use crate::json_input;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const DISPOSITIONS: &[&str] = &[
    "pending",
    "accepted",
    "changes_requested",
    "needs_look",
    "stale",
    "excluded",
];
const MAX_MATCH_BYTES: usize = 2048;

#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MediaView {
    #[serde(default)]
    pub dispositions: Vec<String>,
    #[serde(default)]
    pub same_as: Option<MediaSameAs>,
    #[serde(default)]
    pub suggestions: Option<String>,
    #[serde(default)]
    pub has_note: Option<bool>,
    #[serde(default)]
    pub note_item_ids: Vec<String>,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub group_by: Vec<String>,
    #[serde(default)]
    pub sort: Vec<MediaSort>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MediaSameAs {
    pub item_id: String,
    pub field_ids: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MediaSort {
    #[serde(default)]
    pub field_id: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub order: Option<String>,
}

impl MediaView {
    pub fn valid(&self) -> bool {
        unique_valid(&self.dispositions, 6, |v| DISPOSITIONS.contains(&v))
            && self.same_as.as_ref().is_none_or(same_as_valid)
            && self
                .suggestions
                .as_deref()
                .is_none_or(|s| matches!(s, "has" | "none" | "no_changes_requested"))
            && self.has_note.is_none_or(|flag| flag)
            && (self.note_item_ids.is_empty() || self.has_note == Some(true))
            && unique_valid(&self.note_item_ids, 200, id_valid)
            && unique_valid(&self.columns, 8, id_valid)
            && unique_valid(&self.group_by, 2, id_valid)
            && sorts_valid(&self.sort)
    }
}

pub(super) fn parse_media_filter(bytes: &[u8]) -> Option<MediaView> {
    if bytes.len() > MEDIA_FILTER_BYTES {
        return None;
    }
    let result = json_input::decode(bytes).ok()?;
    let parsed: MediaView = serde_json::from_value(result).ok()?;
    parsed.valid().then_some(parsed)
}

pub(super) fn parse_match_fields(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.len() > MAX_MATCH_BYTES {
        return None;
    }
    let result = json_input::decode(bytes).ok()?;
    let fields: Vec<String> = serde_json::from_value(result).ok()?;
    unique_valid(&fields, 3, id_valid).then_some(fields)
}

fn same_as_valid(same: &MediaSameAs) -> bool {
    id_valid(&same.item_id)
        && !same.field_ids.is_empty()
        && unique_valid(&same.field_ids, 3, id_valid)
}

fn sorts_valid(sorts: &[MediaSort]) -> bool {
    if sorts.len() > 3 {
        return false;
    }
    let mut seen = BTreeSet::new();
    sorts.iter().all(|entry| sort_entry_valid(entry, &mut seen))
}

fn sort_entry_valid<'a>(
    entry: &'a MediaSort,
    seen: &mut BTreeSet<(Option<&'a str>, Option<&'a str>)>,
) -> bool {
    let order = entry.order.as_deref().unwrap_or("ascending");
    match (entry.field_id.as_deref(), entry.key.as_deref()) {
        (Some(field_id), None) => {
            id_valid(field_id)
                && matches!(order, "ascending" | "descending" | "declared_choice_order")
                && seen.insert((Some(field_id), None))
        }
        (None, Some(key)) => {
            matches!(key, "order" | "title")
                && matches!(order, "ascending" | "descending")
                && seen.insert((None, Some(key)))
        }
        _ => false,
    }
}

fn unique_valid(items: &[String], max: usize, check: impl Fn(&str) -> bool) -> bool {
    if items.len() > max {
        return false;
    }
    let mut seen = BTreeSet::new();
    items
        .iter()
        .all(|item| check(item.as_str()) && seen.insert(item.as_str()))
}
