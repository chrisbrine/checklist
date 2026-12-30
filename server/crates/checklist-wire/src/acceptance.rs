//! Acceptance criterion parsing, normalization and required-proof summaries (CL-439).

use serde_json::{Map, Value, json};

const MAX_ITEMS: usize = 200;
const MAX_TEXT_BYTES: usize = 16_000;
const MAX_ID_BYTES: usize = 512;
const MAX_REQUIRED_PROOF: usize = 16;
const PROOF_KINDS: [&str; 4] = ["test", "installed", "native", "owner"];
const PROOF_EXPECTED: &str = "array of proof kinds from test, installed, native, owner";

/// One parsed acceptance criterion and its canonical required proof kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptanceItem<'a> {
    pub text: &'a str,
    pub required_council: Option<&'a str>,
    pub required_proof: Vec<&'static str>,
}

/// Parse one stored or submitted acceptance item (plain string or structured object).
pub fn parse_item(item: &Value, index: usize) -> Result<AcceptanceItem<'_>, (String, String)> {
    match item {
        Value::String(raw) => Ok(AcceptanceItem {
            text: parse_text(raw, &format!("acceptance[{index}]"))?,
            required_proof: Vec::new(),
            required_council: None,
        }),
        Value::Object(obj) => {
            let text_field = format!("acceptance[{index}].text");
            let raw_text = obj
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| text_error(&text_field))?;
            let text = parse_text(raw_text, &text_field)?;
            let required_proof = parse_required_proof(
                obj.get("required_proof"),
                &format!("acceptance[{index}].required_proof"),
            )?;
            Ok(AcceptanceItem {
                text,
                required_proof,
                required_council: obj
                    .get("required_council")
                    .map(council_profile)
                    .transpose()
                    .map_err(|e| {
                        (
                            format!("acceptance[{index}].required_council"),
                            e.to_owned(),
                        )
                    })?,
            })
        }
        _ => Err((
            format!("acceptance[{index}]"),
            "non-empty string or object with text and optional required_proof".into(),
        )),
    }
}

/// Validate and normalize an `acceptance` array on `task_create` or `task_edit`.
///
/// Bare string items remain bare strings for full backwards compatibility.
/// Object items preserve an optional `id` and store canonical deduplicated `required_proof`
/// in `["test", "installed", "native", "owner"]` order when non-empty.
pub fn normalize_items(value: &Value) -> Result<Vec<Value>, (String, String)> {
    let items = value
        .as_array()
        .filter(|list| list.len() <= MAX_ITEMS)
        .ok_or_else(|| {
            (
                "acceptance".into(),
                format!("array of at most {MAX_ITEMS} acceptance items"),
            )
        })?;
    let mut required = None;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let row = normalize_one(item, index)?;
            if let Some(profile) = row.get("required_council")
                && required
                    .replace(profile.clone())
                    .is_some_and(|old| old != *profile)
            {
                return Err((
                    format!("acceptance[{index}].required_council"),
                    "one profile per ticket".into(),
                ));
            }
            Ok(row)
        })
        .collect()
}

/// Summarize acceptance criteria and required proofs for claim, context and review surfaces.
pub fn summarize_requirements(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| {
            let parsed = parse_item(raw, index).ok()?;
            let mut row = json!({
                "item": index,
                "text": parsed.text,
                "required_proof": parsed.required_proof,
            });
            if let Some(profile) = parsed.required_council {
                row["required_council"] = json!(profile);
            }
            Some(row)
        })
        .collect()
}

fn normalize_one(item: &Value, index: usize) -> Result<Value, (String, String)> {
    if item.is_string() {
        parse_item(item, index)?;
        return Ok(item.clone());
    }
    let Some(obj) = item.as_object() else {
        return Err((
            format!("acceptance[{index}]"),
            "non-empty string or object with text and optional required_proof".into(),
        ));
    };
    if let Some(unknown) = obj.keys().find(|key| {
        !matches!(
            key.as_str(),
            "id" | "text" | "required_proof" | "required_council"
        )
    }) {
        return Err((
            format!("acceptance[{index}].{unknown}"),
            "only id, text, required_proof and required_council".into(),
        ));
    }
    let id = parse_optional_id(obj.get("id"), index)?;
    let parsed = parse_item(item, index)?;
    let raw_text = obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or(parsed.text);
    let mut out = Map::new();
    if let Some(id) = id {
        out.insert("id".into(), Value::String(id.to_owned()));
    }
    out.insert("text".into(), Value::String(raw_text.to_owned()));
    if !parsed.required_proof.is_empty() {
        out.insert("required_proof".into(), json!(parsed.required_proof));
    }
    if let Some(profile) = parsed.required_council {
        out.insert("required_council".into(), json!(profile));
    }
    Ok(Value::Object(out))
}

fn council_profile(value: &Value) -> Result<&str, &'static str> {
    match value.as_str() {
        Some(name @ ("full" | "mini" | "small")) => Ok(name),
        _ => Err("profile full, mini or small"),
    }
}

fn parse_optional_id(raw: Option<&Value>, index: usize) -> Result<Option<&str>, (String, String)> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let valid = value
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= MAX_ID_BYTES);
    valid.map(Some).ok_or_else(|| {
        (
            format!("acceptance[{index}].id"),
            format!("non-empty string of at most {MAX_ID_BYTES} bytes"),
        )
    })
}

fn parse_text<'a>(raw: &'a str, field: &str) -> Result<&'a str, (String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.len() > MAX_TEXT_BYTES {
        return Err(text_error(field));
    }
    Ok(trimmed)
}

fn text_error(field: &str) -> (String, String) {
    (
        field.into(),
        format!("non-empty string of at most {MAX_TEXT_BYTES} bytes"),
    )
}

fn parse_required_proof(
    raw: Option<&Value>,
    field: &str,
) -> Result<Vec<&'static str>, (String, String)> {
    let Some(value) = raw else {
        return Ok(Vec::new());
    };
    let list = value
        .as_array()
        .filter(|items| items.len() <= MAX_REQUIRED_PROOF)
        .ok_or_else(|| (field.into(), PROOF_EXPECTED.into()))?;
    let mut present = [false; 4];
    for entry in list {
        let Some(slot) = entry
            .as_str()
            .and_then(|kind| PROOF_KINDS.iter().position(|known| *known == kind))
        else {
            return Err((field.into(), PROOF_EXPECTED.into()));
        };
        present[slot] = true;
    }
    Ok(PROOF_KINDS
        .iter()
        .zip(present)
        .filter_map(|(kind, keep)| keep.then_some(*kind))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_strings_remain_strings_and_objects_normalize_proof_order() {
        let input = json!([
            "Plain text item",
            {"text": "Verified natively", "required_proof": ["owner", "native", "test", "native"]},
            {"id": "keep-id", "text": "Edited on Mac", "required_proof": []},
            {"text": "Minimal object"}
        ]);
        let normalized = normalize_items(&input).unwrap();
        assert_eq!(
            normalized,
            vec![
                json!("Plain text item"),
                json!({"text": "Verified natively", "required_proof": ["test", "native", "owner"]}),
                json!({"id": "keep-id", "text": "Edited on Mac"}),
                json!({"text": "Minimal object"}),
            ]
        );
        let parsed = parse_item(&normalized[1], 1).unwrap();
        assert_eq!(parsed.text, "Verified natively");
        assert_eq!(parsed.required_proof, vec!["test", "native", "owner"]);
    }

    #[test]
    fn rejects_invalid_items_and_names_the_affected_field() {
        assert_eq!(
            normalize_items(&json!(["   "])).unwrap_err().0,
            "acceptance[0]"
        );
        assert_eq!(
            normalize_items(&json!([{"text": ""}])).unwrap_err().0,
            "acceptance[0].text"
        );
        assert_eq!(
            normalize_items(&json!([{"text": "ok", "required_proof": ["manual"]}]))
                .unwrap_err()
                .0,
            "acceptance[0].required_proof"
        );
        assert_eq!(
            normalize_items(&json!([{"text": "ok", "required_proof": "test"}]))
                .unwrap_err()
                .0,
            "acceptance[0].required_proof"
        );
        assert_eq!(
            normalize_items(&json!([{"text": "ok", "extra": 1}]))
                .unwrap_err()
                .0,
            "acceptance[0].extra"
        );
        assert_eq!(
            normalize_items(&json!([{"id": " ", "text": "ok"}]))
                .unwrap_err()
                .0,
            "acceptance[0].id"
        );
        assert_eq!(
            normalize_items(&json!("not-array")).unwrap_err().0,
            "acceptance"
        );
    }

    #[test]
    fn summarizes_requirements_for_exposure() {
        let items = [
            json!("First"),
            json!({"text": "Second", "required_proof": ["installed", "owner"]}),
        ];
        assert_eq!(
            summarize_requirements(&items),
            vec![
                json!({"item": 0, "text": "First", "required_proof": []}),
                json!({"item": 1, "text": "Second", "required_proof": ["installed", "owner"]}),
            ]
        );
    }

    #[test]
    fn council_profile_is_additive_and_unambiguous() {
        use crate::acceptance::{normalize_items, summarize_requirements};
        let mut criteria =
            json!([{"text":"Review","required_council":"mini","required_proof":["test"]},"Plain"]);
        let saved = normalize_items(&criteria).unwrap();
        let summary = summarize_requirements(&saved);
        assert_eq!(summary[0]["required_proof"], json!(["test"]));
        assert_eq!(summary[0]["required_council"], "mini");
        assert!(summary[1].get("required_council").is_none());
        for other in ["small", "bogus"] {
            criteria[1] = json!({"text":"Conflict", "required_council":other});
            assert!(normalize_items(&criteria).is_err());
        }
    }
}
