use super::super::{Result, refusal};
use serde_json::Value;

const EPIC_LIMIT: usize = 2_000_000;

pub(in super::super) fn parse(raw: &str) -> Result<Value> {
    checklist_move_json::decode_source(raw).map_err(refusal)
}

pub(in super::super) fn epic_status(raw: &str) -> &'static str {
    if raw.len() > EPIC_LIMIT {
        "payload_too_large"
    } else {
        "valid"
    }
}

/// Swift envelopes are consulted for lineage before their portable
/// projection. Only the original captured, verified rows reach this function.
pub(in super::super) fn envelope(
    raw: &str,
    id: &str,
    project: Option<&str>,
    family: &str,
    revision: i64,
) -> Result<Value> {
    let value = parse(raw)?;
    let Some(object) = value.as_object() else {
        return Err(refusal("record data must be a JSON object"));
    };
    if id.is_empty()
        || Value::as_str(&value["id"]) != Some(id)
        || revision <= 0
        || value["revision"].as_i64() != Some(revision)
        || match project {
            Some(id) => id.is_empty() || Value::as_str(&value["project_id"]) != Some(id),
            None => object.contains_key("project_id"),
        }
        || match family {
            "profile" => project.is_some(),
            "project" => project != Some(id),
            "storage_hold" => match Value::as_str(&value["kind"]) {
                Some("reader") => project.is_none(),
                Some("media_reference") => {
                    project.is_none()
                        || Value::as_str(&value["owner_id"]).is_none_or(str::is_empty)
                        || Value::as_str(&value["attachment_id"]).is_none_or(str::is_empty)
                        || !matches!(
                            Value::as_str(&value["owner_kind"]),
                            Some("media_intake" | "media_draft_item" | "media_target")
                        )
                        || object.contains_key("expires_at")
                }
                Some("backup") => project.is_some(),
                _ => true,
            },
            _ => project.is_none(),
        }
    {
        return Err(refusal(
            "record envelope identity, scope or revision differs from SQLite",
        ));
    }
    if family == "session"
        && let Some(grants) = object.get("project_ids")
        && !grants.as_array().is_some_and(|items| {
            items
                .iter()
                .all(|item| Value::as_str(item).is_some_and(|id| !id.is_empty()))
        })
    {
        return Err(refusal("invalid historical session project list"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::parse;
    use serde_json::json;

    #[test]
    fn lone_surrogates_are_refused_without_touching_pairs_or_literal_escapes() {
        assert!(parse(r#"{"x\udfff":1}"#).is_err());
        assert!(parse(r#"{"x":"\ud800"}"#).is_err());
        assert!(parse(r#"{"x":"\u0000"}"#).is_err());
        assert!(parse(r#"{"x\u0000":1}"#).is_err());
        assert_eq!(
            parse(r#"{"x":"\ud801\udc37 \\ud800 \\u0000"}"#).unwrap(),
            json!({"x": "\u{10437} \\ud800 \\u0000"})
        );
    }
}
