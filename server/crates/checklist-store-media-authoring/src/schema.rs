use checklist_domain::media_authoring::{atom, bit, number};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(super) struct ShapeError;

struct Field<'a> {
    kind: &'a str,
    required: bool,
    material: bool,
    choices: BTreeSet<&'a str>,
}

pub(super) struct Definition<'a> {
    id: &'a str,
    fields: BTreeMap<&'a str, Field<'a>>,
    slots: BTreeMap<&'a str, Field<'a>>,
    primary: Option<&'a str>,
    references: BTreeSet<&'a str>,
    rate: Option<f64>,
    rate_field: Option<&'a str>,
    pub(super) max_candidates: usize,
}

impl<'a> Definition<'a> {
    pub(super) fn parse(value: &'a Value, type_id: &str) -> Result<Self, ShapeError> {
        let map = object(
            value,
            &[
                "schema_version",
                "id",
                "name",
                "fields",
                "slots",
                "layout",
                "max_candidates",
            ],
        )?;
        let id = identifier(&value["id"])?;
        if id != type_id || value["schema_version"].as_f64() != Some(1.0) {
            return Err(ShapeError);
        }
        text(&value["name"], 256)?;
        let fields = fields(map.get("fields"), false)?;
        let slots = self::fields(map.get("slots"), true)?;
        let max_candidates = match map.get("max_candidates") {
            None => 8,
            Some(n) => n
                .as_f64()
                .filter(|n| n.fract() == 0.0 && (1.0..=8.0).contains(n))
                .ok_or(ShapeError)? as usize,
        };
        let mut result = Self {
            id,
            fields,
            slots,
            primary: None,
            references: BTreeSet::new(),
            rate: None,
            rate_field: None,
            max_candidates,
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
        let expected = match kind {
            "generic" if !playback && explicit_primary.is_none() && self.references.is_empty() => {
                return Ok(());
            }
            "image_compare" if !playback => "image",
            "text_compare" if !playback => "text",
            "audio_compare" if !playback => "audio",
            "video_compare" => "video",
            _ => return Err(ShapeError),
        };
        let mut compatible = self.slots.iter().filter(|(_, slot)| slot.kind == expected);
        self.primary = explicit_primary.or_else(|| {
            let (id, _) = compatible.next()?;
            compatible.next().is_none().then_some(*id)
        });
        if !self
            .primary
            .and_then(|id| self.slots.get(id))
            .is_some_and(|slot| slot.kind == expected && slot.material)
            || self.references.iter().any(|id| {
                Some(*id) == self.primary
                    || !self.slots.get(id).is_some_and(|slot| {
                        slot.kind == expected || expected == "video" && slot.kind == "image"
                    })
            })
        {
            return Err(ShapeError);
        }
        Ok(())
    }

    fn object_layout(
        &mut self,
        layout: &'a Value,
    ) -> Result<(&'a str, Option<&'a str>, bool), ShapeError> {
        let map = object(
            layout,
            &[
                "kind",
                "primary_slot_id",
                "reference_slot_id",
                "reference_slot_ids",
                "review_in_draft",
                "loop",
                "frame_rate",
                "frame_rate_field_id",
            ],
        )?;
        let explicit_primary = map.get("primary_slot_id").map(identifier).transpose()?;
        self.set_reference_slots(map)?;
        boolean(map.get("review_in_draft"), false)?;
        let looping = boolean(map.get("loop"), false)?;
        if let Some(rate) = map.get("frame_rate") {
            self.rate = Some(frame_rate(rate)?);
        }
        self.rate_field = map.get("frame_rate_field_id").map(identifier).transpose()?;
        if let Some(field) = self.rate_field
            && (self.rate.is_some()
                || !self
                    .fields
                    .get(field)
                    .is_some_and(|f| f.kind == "number" && f.material))
        {
            return Err(ShapeError);
        }
        Ok((text(&layout["kind"], 32)?, explicit_primary, looping))
    }

    fn set_reference_slots(&mut self, map: &'a Map<String, Value>) -> Result<(), ShapeError> {
        if let Some(reference) = map.get("reference_slot_id") {
            if map.contains_key("reference_slot_ids") {
                return Err(ShapeError);
            }
            self.references.insert(identifier(reference)?);
        } else {
            self.references = identifiers(map.get("reference_slot_ids"), 7)?;
        }
        Ok(())
    }

    pub(super) fn slot_kind(&self, id: &str) -> Option<&str> {
        self.slots.get(id).map(|slot| slot.kind)
    }

    pub(super) fn material_slot(&self, id: &str, kind: &str) -> bool {
        self.slots
            .get(id)
            .is_some_and(|slot| slot.kind == kind && slot.material)
    }

    pub(super) fn field_material(&self, id: &str) -> Option<bool> {
        self.fields.get(id).map(|field| field.material)
    }

    pub(super) fn metadata(&self, id: &str, value: &Value) -> Result<bool, ShapeError> {
        let field = self.fields.get(id).ok_or(ShapeError)?;
        let valid = match field.kind {
            "short_text" | "long_text" => value.as_str().is_some_and(|s| {
                let limit = if field.kind == "short_text" {
                    1024
                } else {
                    65_536
                };
                s.len() <= limit && (!field.required || !s.trim().is_empty())
            }),
            "number" if self.rate_field == Some(id) => frame_rate(value).is_ok(),
            "number" => value
                .as_f64()
                .is_some_and(|n| n.abs() <= 1_000_000_000_000.0),
            "boolean" => value.is_boolean(),
            "choice" => value.as_str().is_some_and(|s| field.choices.contains(s)),
            _ => false,
        };
        valid.then_some(field.material).ok_or(ShapeError)
    }

    pub(super) fn fields_complete(&self, metadata: &Map<String, Value>) -> bool {
        self.fields
            .iter()
            .all(|(id, f)| !f.required || metadata.contains_key(*id))
    }

    pub(super) fn slots_complete(&self, present: &BTreeSet<&str>) -> bool {
        self.primary.is_none_or(|id| present.contains(id))
            && self
                .slots
                .iter()
                .all(|(id, s)| !s.required || present.contains(id))
    }

    pub(super) fn material_definition(
        &self,
        used: &BTreeSet<&str>,
        present: &BTreeSet<&str>,
    ) -> Vec<u8> {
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
            atom(&mut bytes, &field.choices.len().to_string());
            for choice in &field.choices {
                atom(&mut bytes, choice);
            }
        }
        atom(&mut bytes, &slots.len().to_string());
        for (id, slot) in &slots {
            encode_field(&mut bytes, id, slot);
        }
        optional_atom(&mut bytes, self.primary);
        let references: Vec<_> = self
            .references
            .iter()
            .copied()
            .filter(|id| slots.iter().any(|(slot, _)| **slot == *id))
            .collect();
        optional_atom(&mut bytes, references.first().copied());
        if references.len() > 1 {
            atom(&mut bytes, "additional-reference-slots.v1");
            atom(&mut bytes, &(references.len() - 1).to_string());
            for id in &references[1..] {
                atom(&mut bytes, id);
            }
        }
        if let Some(rate) = self.rate {
            atom(&mut bytes, "frame-rate.v1");
            atom(&mut bytes, &number(rate));
        }
        if let Some(field) = self.rate_field {
            atom(&mut bytes, "frame-rate-field.v1");
            atom(&mut bytes, field);
        }
        bytes
    }
}

fn encode_field(out: &mut Vec<u8>, id: &str, field: &Field<'_>) {
    atom(out, id);
    atom(out, field.kind);
    atom(out, bit(field.required));
    atom(out, bit(field.material));
}

fn optional_atom(out: &mut Vec<u8>, value: Option<&str>) {
    atom(out, bit(value.is_some()));
    if let Some(value) = value {
        atom(out, value);
    }
}

fn fields(value: Option<&Value>, slots: bool) -> Result<BTreeMap<&str, Field<'_>>, ShapeError> {
    let (limit, kinds, keys): (_, &[_], &[_]) = if slots {
        (
            8,
            &["image", "video", "audio", "text"],
            &["id", "label", "kind", "required", "material"],
        )
    } else {
        (
            20,
            &["short_text", "long_text", "number", "boolean", "choice"],
            &["id", "label", "kind", "required", "material", "choices"],
        )
    };
    let mut fields = BTreeMap::new();
    for entry in array(value, limit)? {
        let map = object(entry, keys)?;
        let id = identifier(&entry["id"])?;
        let kind = text(&entry["kind"], 32)?;
        let choices = identifiers(map.get("choices"), 64)?;
        if !kinds.contains(&kind)
            || if kind == "choice" {
                choices.is_empty()
            } else {
                map.contains_key("choices")
            }
        {
            return Err(ShapeError);
        }
        if let Some(label) = map.get("label") {
            text(label, 256)?;
        }
        let field = Field {
            kind,
            choices,
            required: boolean(map.get("required"), false)?,
            material: boolean(map.get("material"), true)?,
        };
        if fields.insert(id, field).is_some() {
            return Err(ShapeError);
        }
    }
    Ok(fields)
}

fn object<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, ShapeError> {
    value
        .as_object()
        .filter(|map| map.keys().all(|key| keys.contains(&key.as_str())))
        .ok_or(ShapeError)
}

fn array(value: Option<&Value>, limit: usize) -> Result<&[Value], ShapeError> {
    match value {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .filter(|a| a.len() <= limit)
            .map(Vec::as_slice)
            .ok_or(ShapeError),
    }
}

fn boolean(value: Option<&Value>, default: bool) -> Result<bool, ShapeError> {
    match value {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or(ShapeError),
    }
}

fn text(value: &Value, limit: usize) -> Result<&str, ShapeError> {
    value
        .as_str()
        .filter(|s| s.len() <= limit && !s.trim().is_empty())
        .ok_or(ShapeError)
}

fn identifier(value: &Value) -> Result<&str, ShapeError> {
    let id = text(value, 256)?;
    if id.chars().any(char::is_control) {
        return Err(ShapeError);
    }
    Ok(id)
}

fn identifiers(value: Option<&Value>, limit: usize) -> Result<BTreeSet<&str>, ShapeError> {
    let values = array(value, limit)?;
    let ids: BTreeSet<_> = values.iter().map(identifier).collect::<Result<_, _>>()?;
    if ids.len() != values.len() {
        return Err(ShapeError);
    }
    Ok(ids)
}

fn frame_rate(value: &Value) -> Result<f64, ShapeError> {
    value
        .as_f64()
        .filter(|n| (1.0..=240.0).contains(n))
        .ok_or(ShapeError)
}
