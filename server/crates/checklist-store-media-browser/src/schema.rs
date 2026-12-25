use checklist_domain::protocol::{
    dto::{MediaField, MediaLayout, MediaSlot, MediaTask, MediaValue},
    id_valid,
};
use serde_json::Value;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct ManagedSlotBatch {
    pub targets: Vec<String>,
    pub ids: Vec<Uuid>,
    pub tickets: Vec<Option<String>>,
    pub versions: Vec<i64>,
    pub sizes: Vec<i64>,
    pub shas: Vec<String>,
    seen: BTreeSet<(String, String)>,
}

impl ManagedSlotBatch {
    pub(crate) fn push_slots(&mut self, target_id: &str, slots: &Value) {
        for slot in slots.as_array().into_iter().flatten() {
            self.push_slot(target_id, slot);
        }
    }

    pub(crate) fn push_slot(&mut self, target_id: &str, slot: &Value) {
        let Some(oid) = slot["object_id"].as_str() else {
            return;
        };
        if !self.seen.insert((target_id.to_owned(), oid.to_owned())) {
            return;
        }
        let (Ok(uuid), Some(ver), Some(size), Some(sha)) = (
            oid.parse::<Uuid>(),
            slot["object_version"].as_i64(),
            slot["size"].as_i64(),
            slot["sha256"].as_str(),
        ) else {
            return;
        };
        self.targets.push(target_id.to_owned());
        self.ids.push(uuid);
        self.tickets
            .push(slot["object_ticket_id"].as_str().map(str::to_owned));
        self.versions.push(ver);
        self.sizes.push(size);
        self.shas.push(sha.to_owned());
    }

    pub(crate) fn bind_to<'a, O>(
        &'a self,
        query: sqlx::query::QueryAs<'a, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
    ) -> sqlx::query::QueryAs<'a, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
        query
            .bind(&self.targets)
            .bind(&self.ids)
            .bind(&self.tickets)
            .bind(&self.versions)
            .bind(&self.sizes)
            .bind(&self.shas)
    }
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut iter = text.char_indices();
    match iter.nth(max_chars) {
        Some((idx, _)) => (text[..idx].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

pub(crate) fn clip_chars(text: &str, max_chars: usize) -> String {
    truncate_chars(text, max_chars).0
}

pub(crate) fn slot_label(schema: &Value, slot_id: &str) -> String {
    let named = schema["slots"].as_array().and_then(|slots| {
        slots.iter().find_map(|s| {
            (s["id"].as_str() == Some(slot_id))
                .then(|| s["label"].as_str())
                .flatten()
                .filter(|label| !label.is_empty())
        })
    });
    let raw = match named {
        Some(label) => label.to_owned(),
        None => default_label(slot_id),
    };
    clip_chars(&raw, 120)
}

pub(crate) fn default_label(id: &str) -> String {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().to_string();
    for ch in chars {
        out.push(if ch == '_' { ' ' } else { ch });
    }
    out
}

pub(crate) fn extract_layout(schema: &Value, slots: &[MediaSlot]) -> MediaLayout {
    let valid_slot = |id: &str| slots.iter().any(|slot| slot.id == id);
    let raw = &schema["layout"];
    if let Some(kind) = raw.as_str() {
        return MediaLayout {
            kind: kind.to_owned(),
            loops: false,
            review_in_draft: false,
            frame_rate: None,
            frame_rate_field_id: None,
            primary_slot_id: None,
            reference_slot_ids: Vec::new(),
        };
    }
    let refs = extract_reference_slots(raw, &valid_slot);
    let rate = raw["frame_rate"]
        .as_f64()
        .filter(|n| n.is_finite() && (1.0..=240.0).contains(n));
    MediaLayout {
        kind: raw["kind"].as_str().unwrap_or("generic").to_owned(),
        loops: raw["loop"].as_bool().unwrap_or(false),
        review_in_draft: raw["review_in_draft"].as_bool().unwrap_or(false),
        frame_rate: rate,
        frame_rate_field_id: raw["frame_rate_field_id"]
            .as_str()
            .filter(|id| id_valid(id))
            .map(str::to_owned),
        primary_slot_id: raw["primary_slot_id"]
            .as_str()
            .filter(|id| valid_slot(id))
            .map(str::to_owned),
        reference_slot_ids: refs,
    }
}

fn extract_reference_slots(raw: &Value, valid_slot: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut refs = Vec::new();
    let mut seen = BTreeSet::new();
    for value in raw["reference_slot_ids"].as_array().into_iter().flatten() {
        if let Some(id) = value.as_str()
            && valid_slot(id)
            && seen.insert(id.to_owned())
        {
            refs.push(id.to_owned());
        }
    }
    if let Some(id) = raw["reference_slot_id"].as_str()
        && valid_slot(id)
        && seen.insert(id.to_owned())
    {
        refs.push(id.to_owned());
    }
    refs.truncate(8);
    refs
}

pub(crate) fn extract_fields(schema: &Value) -> Vec<MediaField> {
    let mut seen = BTreeSet::new();
    schema["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|field| {
            let id = field["id"].as_str().filter(|id| id_valid(id))?;
            if !seen.insert(id.to_owned()) {
                return None;
            }
            let raw_label = field["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| default_label(id));
            let choices = field["choices"]
                .as_array()
                .into_iter()
                .flatten()
                .take(64)
                .filter_map(|v| v.as_str().map(|s| clip_chars(s, 512)))
                .collect();
            let kind = field["kind"]
                .as_str()
                .filter(|k| id_valid(k))
                .unwrap_or("text");
            Some(MediaField {
                id: id.to_owned(),
                label: clip_chars(&raw_label, 120),
                kind: kind.to_owned(),
                choices,
            })
        })
        .take(20)
        .collect()
}

pub(crate) fn extract_slots(schema: &Value) -> Vec<MediaSlot> {
    let mut seen = BTreeSet::new();
    schema["slots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slot| {
            let id = slot["id"].as_str().filter(|id| id_valid(id))?;
            if !seen.insert(id.to_owned()) {
                return None;
            }
            let raw_label = slot["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| default_label(id));
            let kind = slot["kind"]
                .as_str()
                .filter(|k| id_valid(k))
                .unwrap_or("file");
            Some(MediaSlot {
                id: id.to_owned(),
                label: clip_chars(&raw_label, 120),
                kind: kind.to_owned(),
            })
        })
        .take(8)
        .collect()
}

pub(crate) fn value_to_media_value(value: &Value) -> Option<MediaValue> {
    match value {
        Value::String(s) => Some(MediaValue::Text(clip_chars(s, 65_536))),
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(MediaValue::Number),
        Value::Bool(b) => Some(MediaValue::Bool(*b)),
        _ => None,
    }
}

pub(crate) fn build_media_task(
    id: Option<String>,
    key: Option<String>,
    title: Option<String>,
    status_name: Option<String>,
) -> Option<MediaTask> {
    let id = id?;
    Some(MediaTask {
        id,
        key,
        title: title.map(|t| clip_chars(&t, 512)),
        status_name: status_name.map(|s| clip_chars(&s, 120)),
    })
}
