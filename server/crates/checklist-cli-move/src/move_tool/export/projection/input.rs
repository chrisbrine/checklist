use super::super::{Result, refusal};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

const EPIC_LIMIT: usize = 2_000_000;

/// Read the source JSON without the default last-value-wins behavior for
/// duplicate keys. A move must never silently choose between two identities.
pub(in super::super) fn parse(raw: &str) -> Result<Value> {
    let mut input = serde_json::Deserializer::from_str(raw);
    let value = Unique::deserialize(&mut input)?.0;
    input.end()?;
    Ok(value)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(input: D) -> std::result::Result<Self, D::Error> {
        input.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Unique;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_bool<E: Error>(self, value: bool) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_i64<E: Error>(self, value: i64) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_u64<E: Error>(self, value: u64) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_f64<E: Error>(self, value: f64) -> std::result::Result<Unique, E> {
        Number::from_f64(value)
            .map(|n| Unique(Value::Number(n)))
            .ok_or_else(|| E::custom("out of range JSON number"))
    }
    fn visit_str<E: Error>(self, value: &str) -> std::result::Result<Unique, E> {
        Ok(Unique(value.into()))
    }
    fn visit_unit<E: Error>(self) -> std::result::Result<Unique, E> {
        Ok(Unique(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = access.next_element()? {
            values.push(value);
        }
        Ok(Unique(Value::Array(values)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Map::new();
        while let Some((key, Unique(value))) = access.next_entry::<String, Unique>()? {
            if values.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate JSON object key"));
            }
        }
        Ok(Unique(Value::Object(values)))
    }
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
        || value["id"].as_str() != Some(id)
        || revision <= 0
        || value["revision"].as_i64() != Some(revision)
        || match project {
            Some(id) => id.is_empty() || value["project_id"].as_str() != Some(id),
            None => object.contains_key("project_id"),
        }
        || match family {
            "profile" => project.is_some(),
            "project" => project != Some(id),
            "storage_hold" => match value["kind"].as_str() {
                Some("reader") => project.is_none(),
                Some("media_reference") => {
                    project.is_none()
                        || value["owner_id"].as_str().is_none_or(str::is_empty)
                        || value["attachment_id"].as_str().is_none_or(str::is_empty)
                        || !matches!(
                            value["owner_kind"].as_str(),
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
                .all(|item| item.as_str().is_some_and(|id| !id.is_empty()))
        })
    {
        return Err(refusal("invalid historical session project list"));
    }
    Ok(value)
}
