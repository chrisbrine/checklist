use super::{
    Admission, CANDIDATE, CONTEXT, DEFINITION, Fault, ITEM, MANIFEST, Record, TARGET, array,
    get_record, id, insert_record,
    records::{child, new_record, required},
};
use super::{
    canonical::{canonical, manifest_basis, signature},
    schema::Definition,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::{
    identity::identifier_valid,
    media_authoring::{MAX_INLINE_TEXT_BYTES, sha256},
};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) async fn candidates(
    db: &mut PgConnection,
    item: &Record,
    definition: &Definition<'_>,
    input: &Value,
    auth: &Admission,
) -> Result<Vec<Record>, Fault> {
    let values = input
        .as_array()
        .filter(|values| values.len() <= definition.max_candidates)
        .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
    let mut result = Vec::new();
    let mut existing = BTreeSet::new();
    for value in values {
        if value.as_object().is_none_or(|obj| obj.len() != 1) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        if let Some(candidate) = value.get("candidate_id") {
            let candidate = id(candidate)?;
            if !existing.insert(candidate) {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            let candidate = get_record(db, item.project(), CANDIDATE, candidate).await?;
            if candidate.body["item_id"] != item.id() {
                return Err(Fault::rule("FORBIDDEN"));
            }
            result.push(candidate);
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
        let slot_id = super::text(&slot["slot_id"], 256)?;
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

pub async fn target_candidates(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
) -> Result<Vec<Record>, Fault> {
    let mut result = Vec::new();
    for candidate in array(&target.body["candidate_ids"]) {
        result.push(
            child(
                db,
                item.project(),
                CANDIDATE,
                id(candidate)?,
                "item_id",
                item.id(),
            )
            .await?,
        );
    }
    Ok(result)
}

pub struct ShapeInput<'a> {
    pub item_id: &'a str,
    pub title: &'a str,
    pub metadata: &'a Value,
    pub candidates: &'a [Record],
    pub definition: &'a Record,
    pub context: &'a Record,
    pub context_signature: &'a str,
    pub references: &'a Value,
}

/// Recompute the exact comparison basis for a retained or newly captured target.
/// File candidates enter only through the intake component.
pub fn target_shape(input: ShapeInput<'_>) -> Result<Value, Fault> {
    shape(input, false)
}

pub fn target_preview(input: ShapeInput<'_>) -> Result<Value, Fault> {
    shape(input, true)
}

fn text_slot(slot: &Value) -> bool {
    let managed = [
        "attachment_id",
        "object_id",
        "object_version",
        "object_ticket_id",
        "media_kind",
        "size",
    ];
    if managed.iter().all(|key| slot.get(key).is_none()) {
        return slot["text"].is_string();
    }
    let object = slot["object_id"].as_str();
    slot.as_object().is_some_and(|fields| fields.len() == 9)
        && slot.get("text").is_none()
        && slot["media_kind"] == "text"
        && slot["encoding"] == "utf-8-exact-v1"
        && object.is_some_and(|id| {
            uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
        })
        && slot["attachment_id"].as_str() == object
        && slot["object_version"]
            .as_i64()
            .is_some_and(|version| version > 0)
        && slot
            .get("object_ticket_id")
            .is_some_and(|value| value.is_null() || value.as_str().is_some_and(identifier_valid))
        && slot["size"]
            .as_u64()
            .is_some_and(|size| size <= MAX_INLINE_TEXT_BYTES as u64)
        && slot["sha256"].as_str().is_some_and(|sha| {
            sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn shape(input: ShapeInput<'_>, historical: bool) -> Result<Value, Fault> {
    let ShapeInput {
        item_id,
        title,
        metadata,
        candidates,
        definition,
        context,
        context_signature,
        references,
    } = input;
    let schema = Definition::parse(
        &definition.body["schema"],
        required(&definition.body, "type_id")?,
    )?;
    let metadata = metadata
        .as_object()
        .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
    if serde_json::to_vec(metadata)
        .map_err(|_| Fault::rule("INVALID_INPUT"))?
        .len()
        > 32768
    {
        return Err(Fault::rule("INVALID_INPUT"));
    }
    let mut ready = !candidates.is_empty()
        && candidates.len() <= schema.max_candidates
        && schema.fields_complete(metadata);
    let (used, material) = material_metadata(metadata, &schema, historical, &mut ready)?;
    let present = present_slots(candidates, references, &schema, historical, &mut ready)?;
    let material_definition = schema.material_definition(&used, &present);
    let material_definition_signature = sha256(&material_definition);
    let mut content = json!({"material_metadata":material,"candidate_set":candidates.iter()
        .map(|c| json!({"id":c.id(),"signature":c.body["content_signature"]})).collect::<Vec<_>>()});
    if !array(references).is_empty() {
        content["material_references"] = references.clone();
    }
    let content_basis = canonical(&content);
    let content_signature = sha256(&content_basis);
    let basis = json!({"content_signature":content_signature,"material_definition_signature":material_definition_signature,
        "context_signature":context_signature,"rubric":definition.body["rubric"],
        "selection_rule":"single-explicit-winner-v1","material_valid":ready});
    let basis = canonical(&basis);
    Ok(json!({"item_id":item_id,"title":title,"metadata":metadata,
        "candidate_ids":candidates.iter().map(Record::id).collect::<Vec<_>>(),
        "type_revision_id":definition.id(),"context_id":context.id(),"material_references":array(references),
        "content_signature":content_signature,"content_basis_base64":STANDARD.encode(content_basis),
        "material_definition_signature":material_definition_signature,"material_definition_base64":STANDARD.encode(material_definition),
        "context_signature":context_signature,"review_basis_signature":sha256(&basis),
        "review_basis_base64":STANDARD.encode(basis),"publication_ready":ready}))
}

fn material_metadata<'a>(
    metadata: &'a Map<String, Value>,
    schema: &Definition<'_>,
    historical: bool,
    ready: &mut bool,
) -> Result<(BTreeSet<&'a str>, Map<String, Value>), Fault> {
    let mut used = BTreeSet::new();
    let mut material = Map::new();
    for (key, value) in metadata {
        if let Err(error) = schema.metadata(key, value) {
            if !historical {
                return Err(error.into());
            }
            *ready = false;
        }
        if let Some(material_flag) = schema.field_material(key) {
            used.insert(key.as_str());
            if !material_flag {
                continue;
            }
        }
        material.insert(key.clone(), value.clone());
    }
    Ok((used, material))
}

fn present_slots<'a>(
    candidates: &'a [Record],
    references: &'a Value,
    schema: &Definition<'_>,
    historical: bool,
    ready: &mut bool,
) -> Result<BTreeSet<&'a str>, Fault> {
    let mut present = BTreeSet::new();
    for candidate in candidates {
        let slots = candidate_slots(candidate, schema, historical, ready)?;
        *ready &= schema.slots_complete(&slots);
        present.extend(slots);
    }
    for reference in array(references) {
        let slot = required(reference, "slot_id")?;
        if schema.material_slot(slot, required(reference, "kind")?) {
            present.insert(slot);
        } else if historical {
            *ready = false;
        } else {
            return Err(Fault::rule("INVALID_INPUT"));
        }
    }
    Ok(present)
}

fn candidate_slots<'a>(
    candidate: &'a Record,
    schema: &Definition<'_>,
    historical: bool,
    ready: &mut bool,
) -> Result<BTreeSet<&'a str>, Fault> {
    let mut candidate_slots = BTreeSet::new();
    for slot in array(&candidate.body["slots"]) {
        let id = required(slot, "slot_id")?;
        let kind = schema.slot_kind(id);
        let compatible = match kind {
            Some("text") => text_slot(slot),
            Some(kind) => slot["media_kind"] == kind && slot["attachment_id"].is_string(),
            None => false,
        };
        if !compatible || !candidate_slots.insert(id) {
            if !historical {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            *ready = false;
        }
    }
    Ok(candidate_slots)
}

pub async fn save_target(
    db: &mut PgConnection,
    item: &Record,
    mut shape: Value,
    prev: Option<&Record>,
    auth: &Admission,
) -> Result<Record, Fault> {
    shape["round_id"] = item.body["round_id"].clone();
    let mut refs = vec![
        item.reference(),
        json!({"type":DEFINITION,"id":shape["type_revision_id"],"revision":1}),
        json!({"type":CONTEXT,"id":shape["context_id"],"revision":1}),
    ];
    refs.extend(
        array(&shape["candidate_ids"])
            .iter()
            .map(|id| json!({"type":CANDIDATE,"id":id,"revision":1})),
    );
    if let Some(prev) = prev {
        refs.push(prev.reference());
        for field in ["attachment_owner_id", "attachment_reference_ids"] {
            if let Some(value) = prev.body.get(field) {
                shape[field] = value.clone();
            }
        }
    }
    if let Some(owner) = shape["attachment_owner_id"].as_str() {
        refs.push(json!({"type":"storage_job","id":owner}));
    }
    refs.extend(
        array(&shape["attachment_reference_ids"])
            .iter()
            .map(|id| json!({"type":"storage_hold","id":id})),
    );
    for reference in array(&shape["material_references"]) {
        refs.push(json!({"type":TARGET,"id":reference["target_id"],"revision":1}));
        refs.push(
            json!({"type":"media_owner_decision","id":reference["decision_id"],"revision":1}),
        );
    }
    let target = new_record(TARGET, item.project(), shape, refs, auth);
    insert_record(db, &target, auth.proof).await?;
    Ok(target)
}

/// Build the canonical immutable manifest body from exact, scoped members.
/// Publication admits the selected target set and advances the round separately.
pub fn build_manifest(
    round: &Record,
    definition: &Record,
    context: &Record,
    targets: &[(&Record, &Record)],
) -> Result<Value, Fault> {
    if definition.family != DEFINITION
        || context.family != CONTEXT
        || definition.project() != round.project()
        || context.project() != round.project()
        || context.body["round_id"] != round.id()
        || context.body["type_revision_id"] != definition.id()
    {
        return Err(Fault::rule("MEDIA_CONTEXT_CHANGED"));
    }
    let mut members = Vec::new();
    let mut unique = BTreeSet::new();
    for (item, target) in targets {
        if item.family != ITEM
            || target.family != TARGET
            || item.project() != round.project()
            || target.project() != round.project()
            || item.body["round_id"] != round.id()
            || target.body["item_id"] != item.id()
            || target.body["type_revision_id"] != definition.id()
            || target.body["context_id"] != context.id()
            || target.body["publication_ready"] != true
            || !unique.insert(item.id())
        {
            return Err(Fault::rule("MEDIA_MANIFEST_CHANGED"));
        }
        members.push(
            json!({"item_id":item.id(),"target_id":target.id(),"target_revision":target.revision(),
            "review_basis_signature":required(&target.body,"review_basis_signature")?}),
        );
    }
    let mut basis = manifest_basis(round.id(), definition.id(), context.id(), members);
    let bytes = canonical(&basis);
    basis["digest"] = json!(sha256(&bytes));
    basis["canonical_basis_base64"] = json!(STANDARD.encode(bytes));
    let mut references = vec![
        round.reference(),
        definition.reference(),
        context.reference(),
    ];
    for (item, target) in targets {
        references.extend([item.reference(), target.reference()]);
    }
    if let Some(id) = round.body["manifest_id"].as_str() {
        references.push(json!({"type":MANIFEST,"id":id,"revision":1}));
    }
    basis["record_references"] = json!(references);
    Ok(basis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_slots_accept_legacy_literals_and_only_exact_managed_references() {
        assert!(text_slot(
            &json!({"slot_id":"description","text":"literal"})
        ));
        let exact = json!({"slot_id":"description","sha256":"a".repeat(64),
            "attachment_id":"11dc9f16-48ed-44a7-bd4b-a5f03910f87f",
            "object_id":"11dc9f16-48ed-44a7-bd4b-a5f03910f87f","object_version":1,
            "object_ticket_id":null,"media_kind":"text","size":12,"encoding":"utf-8-exact-v1"});
        assert!(text_slot(&exact));
        for (field, bad_value) in [
            ("encoding", json!("utf-8")),
            (
                "attachment_id",
                json!("11dc9f16-48ed-44a7-bd4b-a5f03910f87e"),
            ),
            ("sha256", json!("g".repeat(64))),
            ("object_version", json!(0)),
            ("size", json!(MAX_INLINE_TEXT_BYTES + 1)),
            ("text", json!("inline injection")),
            ("path", json!("extraneous field")),
        ] {
            let mut changed = exact.clone();
            changed[field] = bad_value;
            assert!(!text_slot(&changed), "{field}");
        }
        let mut missing = exact;
        let mut alias = missing.clone();
        alias["object_id"] = json!("11DC9F16-48ED-44A7-BD4B-A5F03910F87F");
        alias["attachment_id"] = alias["object_id"].clone();
        assert!(!text_slot(&alias));
        missing.as_object_mut().unwrap().remove("object_ticket_id");
        assert!(!text_slot(&missing));
    }
}
