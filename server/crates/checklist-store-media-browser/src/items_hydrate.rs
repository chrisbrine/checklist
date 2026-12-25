use crate::{clip_chars, slot_label, truncate_chars, value_to_media_value};
use checklist_domain::protocol::{
    dto::{MediaFact, MediaReference, MediaText},
    id_valid,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) const PAGE_TEXT_CHARS: usize = 2048;
const SINGLE_TEXT_BYTES: usize = 256 * 1024;
const DETAIL_TOTAL_TEXT_BYTES: usize = 3 * 1024 * 1024;
const PLAIN_NAME_FIELDS: &[&str] = &["character", "animation_label", "direction", "take"];

pub(crate) struct LayoutInfo {
    pub primary_slot_id: Option<String>,
    pub reference_slots: HashMap<String, MediaReference>,
    pub frame_rate: Option<f64>,
    pub frame_rate_field_id: Option<String>,
    slot_labels: HashMap<String, String>,
    schema_fields: Vec<String>,
}

impl LayoutInfo {
    pub(crate) fn from_schema(schema: &Value) -> Self {
        let layout = &schema["layout"];
        let primary_slot_id = layout["primary_slot_id"].as_str().map(str::to_owned);
        let frame_rate_field_id = layout["frame_rate_field_id"].as_str().map(str::to_owned);
        let frame_rate = layout["frame_rate"]
            .as_f64()
            .filter(|n| n.is_finite() && (1.0..=240.0).contains(n));
        let reference_slots = build_reference_slots(schema, layout);
        let slot_labels = schema["slots"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                s["id"]
                    .as_str()
                    .map(|id| (id.to_owned(), slot_label(schema, id)))
            })
            .collect();
        let schema_fields = schema["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["id"].as_str().map(str::to_owned))
            .collect();
        Self {
            primary_slot_id,
            reference_slots,
            frame_rate,
            frame_rate_field_id,
            slot_labels,
            schema_fields,
        }
    }

    pub(crate) fn label(&self, slot_id: &str) -> String {
        self.slot_labels
            .get(slot_id)
            .cloned()
            .unwrap_or_else(|| clip_chars(&crate::default_label(slot_id), 120))
    }

    pub(crate) fn frame_rate_for(&self, metadata: &Value) -> Option<f64> {
        let field = self.frame_rate_field_id.as_deref().unwrap_or("frame_rate");
        let stated = match &metadata[field] {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.parse::<f64>().ok(),
            _ => None,
        }
        .filter(|n| n.is_finite() && (1.0..=240.0).contains(n));
        stated.or(self.frame_rate)
    }

    pub(crate) fn metadata_facts(
        &self,
        metadata: &Value,
        columns: Option<&[String]>,
    ) -> Vec<MediaFact> {
        let Some(map) = metadata.as_object() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for fid in self
            .schema_fields
            .iter()
            .filter(|f| self.allow_field(f, columns))
        {
            push_fact(fid, map, &mut seen, &mut out);
        }
        if columns.is_none() {
            append_extra_facts(map, &mut seen, &mut out);
        }
        out
    }

    fn allow_field(&self, fid: &str, columns: Option<&[String]>) -> bool {
        match columns {
            None => true,
            Some(cols) => {
                cols.iter().any(|c| c == fid)
                    || (PLAIN_NAME_FIELDS.contains(&fid)
                        && self.schema_fields.iter().any(|s| s == fid))
            }
        }
    }
}

fn build_reference_slots(schema: &Value, layout: &Value) -> HashMap<String, MediaReference> {
    let mut ref_order = Vec::new();
    for val in layout["reference_slot_ids"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(id) = val.as_str()
            && !ref_order.iter().any(|s| s == id)
        {
            ref_order.push(id.to_owned());
        }
    }
    if let Some(id) = layout["reference_slot_id"].as_str()
        && !ref_order.iter().any(|s| s == id)
    {
        ref_order.push(id.to_owned());
    }
    ref_order
        .into_iter()
        .enumerate()
        .map(|(idx, id)| {
            let label = slot_label(schema, &id);
            (
                id,
                MediaReference {
                    place: (idx + 1) as u32,
                    label,
                },
            )
        })
        .collect()
}

fn push_fact<'a>(
    fid: &'a str,
    map: &Map<String, Value>,
    seen: &mut BTreeSet<&'a str>,
    out: &mut Vec<MediaFact>,
) {
    if out.len() >= 20 || !id_valid(fid) {
        return;
    }
    if let Some(raw) = map.get(fid)
        && let Some(val) = value_to_media_value(raw)
        && seen.insert(fid)
    {
        out.push(MediaFact {
            field_id: fid.to_owned(),
            value: val,
        });
    }
}

fn append_extra_facts<'a>(
    map: &'a Map<String, Value>,
    seen: &mut BTreeSet<&'a str>,
    out: &mut Vec<MediaFact>,
) {
    let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
    for (fid, _) in sorted {
        push_fact(fid, map, seen, out);
    }
}

pub(crate) fn hint_text(metadata: &Value) -> Option<String> {
    metadata["hint"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| clip_chars(s, 4000))
}

pub(crate) fn project_texts(
    candidates: &[Value],
    layout: &LayoutInfo,
    max_chars: Option<usize>,
) -> Vec<MediaText> {
    let multi = candidates.len() > 1;
    let mut out = Vec::new();
    for (c_idx, cand) in candidates.iter().enumerate() {
        let candidate = multi.then_some((c_idx + 1) as u32);
        append_candidate_texts(&cand["body"], candidate, layout, max_chars, &mut out);
        if out.len() >= 64 {
            break;
        }
    }
    if max_chars.is_none() {
        cap_total_texts(&mut out, DETAIL_TOTAL_TEXT_BYTES);
    }
    out
}

fn append_candidate_texts(
    body: &Value,
    candidate: Option<u32>,
    layout: &LayoutInfo,
    max_chars: Option<usize>,
    out: &mut Vec<MediaText>,
) {
    for slot in body["slots"].as_array().into_iter().flatten() {
        if out.len() >= 64 {
            break;
        }
        let Some(raw) = slot["text"].as_str() else {
            continue;
        };
        let slot_id = slot["slot_id"].as_str().unwrap_or_default();
        let (text, truncated) = clip_slot_text(raw, max_chars);
        out.push(MediaText {
            candidate,
            reference: layout.reference_slots.get(slot_id).map(clone_reference),
            label: layout.label(slot_id),
            text,
            truncated,
            size: raw.len().to_string(),
        });
    }
}

fn clip_slot_text(raw: &str, max_chars: Option<usize>) -> (String, bool) {
    match max_chars {
        Some(cap) => truncate_chars(raw, cap),
        None if raw.len() > SINGLE_TEXT_BYTES => {
            let cut = floor_char_boundary(raw, SINGLE_TEXT_BYTES);
            (raw[..cut].to_owned(), true)
        }
        None => (raw.to_owned(), false),
    }
}

fn cap_total_texts(texts: &mut [MediaText], max_bytes: usize) {
    let mut total: usize = texts.iter().map(|t| t.text.len()).sum();
    while total > max_bytes {
        let Some((idx, len)) = texts
            .iter()
            .enumerate()
            .map(|(i, t)| (i, t.text.len()))
            .max_by_key(|(_, l)| *l)
            .filter(|(_, l)| *l > 0)
        else {
            break;
        };
        let excess = total - max_bytes;
        let target = len.saturating_sub(excess.max(len / 4).max(1));
        let cut = floor_char_boundary(&texts[idx].text, target);
        let removed = texts[idx].text.len() - cut;
        texts[idx].text.truncate(cut);
        texts[idx].truncated = true;
        total -= removed;
        if removed == 0 {
            break;
        }
    }
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(crate) fn clone_reference(r: &MediaReference) -> MediaReference {
    MediaReference {
        place: r.place,
        label: r.label.clone(),
    }
}

pub(crate) fn string_array(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(crate) fn candidate_place(winner: Option<&str>, candidates: &[&str]) -> Option<u32> {
    let winner = winner?;
    candidates
        .iter()
        .position(|id| *id == winner)
        .map(|idx| (idx + 1) as u32)
}

pub(crate) fn dismissed_set(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}
