mod fields;

use checklist_domain::media_authoring::{atom, bit, number};
use fields::{Field, boolean, identifier, identifiers, object, parse_fields, text};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub use fields::frame_rate;

#[derive(Debug)]
pub struct ShapeError;

pub struct Definition<'a> {
    id: &'a str,
    fields: BTreeMap<&'a str, Field<'a>>,
    slots: BTreeMap<&'a str, Field<'a>>,
    primary: Option<&'a str>,
    references: BTreeSet<&'a str>,
    rate: Option<f64>,
    rate_field: Option<&'a str>,
    pub max_candidates: usize,
}

fn valid_text_metadata(value: &Value, limit: usize, required: bool) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() <= limit && (!required || !s.trim().is_empty()))
}

fn encode_choices(bytes: &mut Vec<u8>, choices: &BTreeSet<&str>) {
    atom(bytes, &choices.len().to_string());
    for choice in choices {
        atom(bytes, choice);
    }
}

fn parse_max_candidates(value: Option<&Value>) -> Result<usize, ShapeError> {
    let Some(n) = value else {
        return Ok(8);
    };
    let n = n
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (1.0..=8.0).contains(n))
        .ok_or(ShapeError)?;
    Ok(n as usize)
}

fn expected_layout_slot(kind: &str, playback: bool) -> Option<&'static str> {
    match kind {
        "image_compare" if !playback => Some("image"),
        "text_compare" if !playback => Some("text"),
        "audio_compare" if !playback => Some("audio"),
        "video_compare" => Some("video"),
        _ => None,
    }
}

impl<'a> Definition<'a> {
    pub fn parse(value: &'a Value, type_id: &str) -> Result<Self, ShapeError> {
        const KEYS: &[&str] = &[
            "schema_version", "id", "name", "fields", "slots", "layout", "max_candidates",
        ];
        let map = object(value, KEYS)?;
        let id = identifier(&value["id"])?;
        if id != type_id || value["schema_version"].as_f64() != Some(1.0) {
            return Err(ShapeError);
        }
        text(&value["name"], 256)?;
        let mut result = Self {
            id,
            fields: parse_fields(map.get("fields"), false)?,
            slots: parse_fields(map.get("slots"), true)?,
            primary: None,
            references: BTreeSet::new(),
            rate: None,
            rate_field: None,
            max_candidates: parse_max_candidates(map.get("max_candidates"))?,
        };
        if let Some(layout) = map.get("layout") {
            result.layout(layout)?;
        }
        Ok(result)
    }

    fn layout(&mut self, layout: &'a Value) -> Result<(), ShapeError> {
        let (kind, explicit_primary, looping) = match layout.as_str() {
            Some(kind) => (kind, None, false),
            None => self.object_layout(layout)?,
        };
        let playback = looping || self.rate.is_some() || self.rate_field.is_some();
        if kind == "generic" {
            return (!playback && explicit_primary.is_none() && self.references.is_empty())
                .then_some(())
                .ok_or(ShapeError);
        }
        let expected = expected_layout_slot(kind, playback).ok_or(ShapeError)?;
        self.bind_layout_slots(explicit_primary, expected)
    }

    fn bind_layout_slots(
        &mut self,
        explicit_primary: Option<&'a str>,
        expected: &str,
    ) -> Result<(), ShapeError> {
        let mut compatible = self.slots.iter().filter(|(_, slot)| slot.kind == expected);
        self.primary = explicit_primary.or_else(|| {
            let (id, _) = compatible.next()?;
            compatible.next().is_none().then_some(*id)
        });
        let primary_ok = self
            .primary
            .and_then(|id| self.slots.get(id))
            .is_some_and(|s| s.kind == expected && s.material);
        let refs_ok = self.references.iter().all(|id| self.reference_slot_ok(id, expected));
        (primary_ok && refs_ok).then_some(()).ok_or(ShapeError)
    }

    fn reference_slot_ok(&self, id: &str, expected: &str) -> bool {
        Some(id) != self.primary
            && self
                .slots
                .get(id)
                .is_some_and(|s| s.kind == expected || (expected == "video" && s.kind == "image"))
    }

    fn object_layout(
        &mut self,
        layout: &'a Value,
    ) -> Result<(&'a str, Option<&'a str>, bool), ShapeError> {
        const KEYS: &[&str] = &[
            "kind", "primary_slot_id", "reference_slot_id", "reference_slot_ids",
            "review_in_draft", "loop", "frame_rate", "frame_rate_field_id",
        ];
        let map = object(layout, KEYS)?;
        let explicit_primary = map.get("primary_slot_id").map(identifier).transpose()?;
        self.set_reference_slots(map)?;
        boolean(map.get("review_in_draft"), false)?;
        let looping = boolean(map.get("loop"), false)?;
        self.rate = map.get("frame_rate").map(frame_rate).transpose()?;
        self.rate_field = map.get("frame_rate_field_id").map(identifier).transpose()?;
        let bad_rate = self.rate_field.is_some_and(|f| {
            self.rate.is_some()
                || !self.fields.get(f).is_some_and(|d| d.kind == "number" && d.material)
        });
        if bad_rate {
            return Err(ShapeError);
        }
        Ok((text(&layout["kind"], 32)?, explicit_primary, looping))
    }

    fn set_reference_slots(&mut self, map: &'a Map<String, Value>) -> Result<(), ShapeError> {
        if map.contains_key("reference_slot_id") && map.contains_key("reference_slot_ids") {
            return Err(ShapeError);
        }
        if let Some(reference) = map.get("reference_slot_id") {
            self.references.insert(identifier(reference)?);
        } else {
            self.references = identifiers(map.get("reference_slot_ids"), 7)?;
        }
        Ok(())
    }

    pub fn slot_kind(&self, id: &str) -> Option<&str> {
        self.slots.get(id).map(|slot| slot.kind)
    }

    pub fn material_slot(&self, id: &str, kind: &str) -> bool {
        self.slots.get(id).is_some_and(|slot| slot.kind == kind && slot.material)
    }

    pub fn field_material(&self, id: &str) -> Option<bool> {
        self.fields.get(id).map(|field| field.material)
    }

    pub fn metadata(&self, id: &str, value: &Value) -> Result<bool, ShapeError> {
        let field = self.fields.get(id).ok_or(ShapeError)?;
        let valid = match field.kind {
            "short_text" => valid_text_metadata(value, 1024, field.required),
            "long_text" => valid_text_metadata(value, 65_536, field.required),
            "number" if self.rate_field == Some(id) => frame_rate(value).is_ok(),
            "number" => value.as_f64().is_some_and(|n| n.abs() <= 1_000_000_000_000.0),
            "boolean" => value.is_boolean(),
            "choice" => value.as_str().is_some_and(|s| field.choices.contains(s)),
            _ => false,
        };
        valid.then_some(field.material).ok_or(ShapeError)
    }

    pub fn fields_complete(&self, metadata: &Map<String, Value>) -> bool {
        self.fields.iter().all(|(id, f)| !f.required || metadata.contains_key(*id))
    }

    pub fn slots_complete(&self, present: &BTreeSet<&str>) -> bool {
        self.primary.is_none_or(|id| present.contains(id))
            && self.slots.iter().all(|(id, s)| !s.required || present.contains(id))
    }

    pub fn material_definition(&self, used: &BTreeSet<&str>, present: &BTreeSet<&str>) -> Vec<u8> {
        let fields: Vec<_> = self
            .fields
            .iter()
            .filter(|(id, f)| f.required || f.material && used.contains(*id))
            .collect();
        let slots: Vec<_> = self
            .slots
            .iter()
            .filter(|(id, s)| {
                s.required || s.material && present.contains(*id) || Some(**id) == self.primary
            })
            .collect();
        let mut bytes = Vec::new();
        atom(&mut bytes, "checklist.media.material-definition.v1");
        atom(&mut bytes, self.id);
        atom(&mut bytes, &fields.len().to_string());
        for (id, field) in fields {
            encode_field(&mut bytes, id, field);
            encode_choices(&mut bytes, &field.choices);
        }
        atom(&mut bytes, &slots.len().to_string());
        for (id, slot) in &slots {
            encode_field(&mut bytes, id, slot);
        }
        self.encode_layout_atoms(&mut bytes, &slots);
        bytes
    }

    fn encode_layout_atoms(&self, bytes: &mut Vec<u8>, slots: &[(&&str, &Field<'_>)]) {
        optional_atom(bytes, self.primary);
        let refs: Vec<_> = self
            .references
            .iter()
            .copied()
            .filter(|id| slots.iter().any(|(slot, _)| **slot == *id))
            .collect();
        optional_atom(bytes, refs.first().copied());
        if refs.len() > 1 {
            atom(bytes, "additional-reference-slots.v1");
            atom(bytes, &(refs.len() - 1).to_string());
            refs[1..].iter().for_each(|id| atom(bytes, id));
        }
        if let Some(rate) = self.rate {
            atom(bytes, "frame-rate.v1");
            atom(bytes, &number(rate));
        }
        if let Some(field) = self.rate_field {
            atom(bytes, "frame-rate-field.v1");
            atom(bytes, field);
        }
    }
}

fn encode_field(out: &mut Vec<u8>, id: &str, field: &Field<'_>) {
    for part in [id, field.kind, bit(field.required), bit(field.material)] {
        atom(out, part);
    }
}

fn optional_atom(out: &mut Vec<u8>, value: Option<&str>) {
    atom(out, bit(value.is_some()));
    if let Some(value) = value {
        atom(out, value);
    }
}
