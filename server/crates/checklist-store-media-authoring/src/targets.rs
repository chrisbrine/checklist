mod candidates;

pub(super) use candidates::candidates;
pub use candidates::{check_borrowed_step, remaining_borrowed, target_candidates};

use super::{
    Admission, CANDIDATE, CONTEXT, DEFINITION, Fault, Record, TARGET, array, insert_record,
    records::{new_record, required},
};
use super::{canonical::canonical, schema::Definition};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::{
    identity::identifier_valid,
    media_authoring::{MAX_INLINE_TEXT_BYTES, sha256},
};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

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
pub fn target_shape(input: ShapeInput<'_>) -> Result<Value, Fault> { shape(input, false) }
pub fn target_preview(input: ShapeInput<'_>) -> Result<Value, Fault> { shape(input, true) }

/// Evaluate retained Draft readiness over preloaded JSON values using `target_preview`'s exact rules.
pub fn target_ready_from_values(def: &Value, target: &Value, cands: &[&Value]) -> Result<bool, Fault> {
    Ok(eval_material(def, &target["metadata"], cands, &target["material_references"], true)?.0)
}

type EvalOut<'a> = (bool, Definition<'a>, BTreeSet<&'a str>, BTreeSet<&'a str>, Map<String, Value>);

fn eval_material<'a>(
    def: &'a Value, meta: &'a Value, cands: &'a [&'a Value], refs: &'a Value, historical: bool,
) -> Result<EvalOut<'a>, Fault> {
    let bad = || Fault::rule("INVALID_INPUT");
    let schema = Definition::parse(&def["schema"], required(def, "type_id")?)?;
    let meta = meta.as_object().ok_or_else(bad)?;
    if serde_json::to_vec(meta).map_err(|_| bad())?.len() > 32768 { return Err(bad()); }
    let mut ready = !cands.is_empty() && cands.len() <= schema.max_candidates && schema.fields_complete(meta);
    let (used, material) = material_metadata(meta, &schema, historical, &mut ready)?;
    let present = present_slots(cands, refs, &schema, historical, &mut ready)?;
    Ok((ready, schema, used, present, material))
}

fn text_slot(slot: &Value) -> bool {
    const MANAGED: [&str; 6] = ["attachment_id", "object_id", "object_version", "object_ticket_id", "media_kind", "size"];
    if MANAGED.iter().all(|key| slot.get(key).is_none()) { return slot["text"].is_string(); }
    let object = slot["object_id"].as_str();
    let valid_id = |id: &str| uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id);
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    slot.as_object().is_some_and(|f| f.len() == 9) && slot.get("text").is_none()
        && slot["media_kind"] == "text" && slot["encoding"] == "utf-8-exact-v1"
        && object.is_some_and(valid_id) && slot["attachment_id"].as_str() == object
        && slot["object_version"].as_i64().is_some_and(|v| v > 0)
        && slot.get("object_ticket_id").is_some_and(|v| v.is_null() || v.as_str().is_some_and(identifier_valid))
        && slot["size"].as_u64().is_some_and(|n| n <= MAX_INLINE_TEXT_BYTES as u64)
        && slot["sha256"].as_str().is_some_and(hex)
}

fn shape(input: ShapeInput<'_>, historical: bool) -> Result<Value, Fault> {
    let ShapeInput { item_id, title, metadata, candidates, definition, context, context_signature, references } = input;
    let bodies: Vec<&Value> = candidates.iter().map(|c| &c.body).collect();
    let (ready, schema, used, present, material) =
        eval_material(&definition.body, metadata, &bodies, references, historical)?;
    let material_definition = schema.material_definition(&used, &present);
    let material_definition_signature = sha256(&material_definition);
    let mut content = json!({"material_metadata":material,"candidate_set":candidates.iter()
        .map(|c| json!({"id":c.id(),"signature":c.body["content_signature"]})).collect::<Vec<_>>()});
    if !array(references).is_empty() { content["material_references"] = references.clone(); }
    let content_basis = canonical(&content);
    let content_signature = sha256(&content_basis);
    let basis = canonical(&json!({"content_signature":content_signature,
        "material_definition_signature":material_definition_signature,"context_signature":context_signature,
        "rubric":definition.body["rubric"],"selection_rule":"single-explicit-winner-v1","material_valid":ready}));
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
            record_or_fail(historical, error.into(), ready)?;
        }
        let material_flag = schema.field_material(key);
        if material_flag.is_some() {
            used.insert(key.as_str());
        }
        if material_flag != Some(false) {
            material.insert(key.clone(), value.clone());
        }
    }
    Ok((used, material))
}

fn record_or_fail(historical: bool, fault: Fault, ready: &mut bool) -> Result<(), Fault> {
    if !historical {
        return Err(fault);
    }
    *ready = false;
    Ok(())
}

fn present_slots<'a>(
    candidates: &'a [&'a Value],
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
    candidate: &'a Value,
    schema: &Definition<'_>,
    historical: bool,
    ready: &mut bool,
) -> Result<BTreeSet<&'a str>, Fault> {
    let mut candidate_slots = BTreeSet::new();
    for slot in array(&candidate["slots"]) {
        let id = required(slot, "slot_id")?;
        let kind = schema.slot_kind(id);
        let compatible = match kind {
            Some("text") => text_slot(slot),
            Some(kind) => slot["media_kind"] == kind && slot["attachment_id"].is_string(),
            None => false,
        };
        if !compatible || !candidate_slots.insert(id) {
            record_or_fail(historical, Fault::rule("INVALID_INPUT"), ready)?;
        }
    }
    Ok(candidate_slots)
}

fn copy_prev_attachments(shape: &mut Value, prev: &Record) {
    for field in ["attachment_owner_id", "attachment_reference_ids"] {
        if let Some(value) = prev.body.get(field) {
            shape[field] = value.clone();
        }
    }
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
        copy_prev_attachments(&mut shape, prev);
    }
    if let Some(owner) = shape["attachment_owner_id"].as_str() {
        refs.push(json!({"type":"storage_job","id":owner}));
    }
    refs.extend(
        array(&shape["attachment_reference_ids"])
            .iter()
            .map(|id| json!({"type":"storage_hold","id":id})),
    );
    for r in array(&shape["material_references"]) {
        refs.push(json!({"type":TARGET,"id":r["target_id"],"revision":1}));
        refs.push(json!({"type":"media_owner_decision","id":r["decision_id"],"revision":1}));
    }
    let target = new_record(TARGET, item.project(), shape, refs, auth);
    insert_record(db, &target, auth.proof).await?;
    Ok(target)
}

pub async fn link_original(db: &mut PgConnection, rec: &Record, slot: &Value) -> Result<(), Fault> {
    let bad = |_| Fault::rule("CANONICAL_RECORD_INVALID");
    let id: uuid::Uuid = required(slot, "object_id")?.parse().map_err(bad)?;
    let q = sqlx::query(include_str!("targets/link_original.sql"))
        .bind(id)
        .bind(rec.family);
    q.bind(rec.id())
        .bind(rec.project())
        .bind(slot["object_ticket_id"].as_str())
        .execute(db)
        .await?;
    Ok(())
}

pub async fn attach_target(db: &mut PgConnection, t: &Record, c: &[Record]) -> Result<(), Fault> {
    for slot in crate::reads::managed_slots(c) {
        link_original(db, t, slot).await?;
    }
    Ok(())
}

pub async fn release_originals(db: &mut PgConnection, rec: &Record) -> Result<(), Fault> {
    let q = sqlx::query(include_str!("targets/release_originals.sql")).bind(rec.project());
    q.bind(rec.family).bind(rec.id()).execute(db).await?;
    Ok(())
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
