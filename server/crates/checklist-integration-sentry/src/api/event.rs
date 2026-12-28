//! Sentry API v0 full event DTOs (exceptions, stack frames, breadcrumbs, contexts, tags, request, user).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::api::issue::SentryReleaseRef;

pub(super) fn null_default<'de, T: Deserialize<'de> + Default, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn tag_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::String(text) => Ok(text),
        Value::Null => Ok(String::new()),
        val @ (Value::Bool(_) | Value::Number(_)) => Ok(val.to_string()),
        _ => Err(serde::de::Error::custom("expected scalar Sentry tag")),
    }
}

/// Full Sentry event payload from `/events/latest/` or `/events/recommended/`.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryEvent {
    #[serde(default, rename = "eventID")]
    pub(crate) event_id: Option<String>,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) message: Option<String>,
    #[serde(default)]
    pub(crate) culprit: Option<String>,
    #[serde(default)]
    pub(crate) platform: Option<String>,
    #[serde(default, rename = "dateCreated")]
    pub(crate) date_created: Option<String>,
    #[serde(default)]
    pub(crate) release: Option<SentryReleaseRef>,
    #[serde(default, deserialize_with = "null_default")]
    pub(crate) tags: Vec<SentryEventTag>,
    #[serde(default, deserialize_with = "null_default")]
    pub(crate) contexts: BTreeMap<String, Value>,
    #[serde(default)]
    pub(crate) user: Option<Value>,
    #[serde(default, deserialize_with = "null_default")]
    pub(crate) entries: Vec<SentryEventEntry>,
}

impl SentryEvent {
    /// Canonical event identifier (`eventID` falling back to `id`).
    pub(crate) fn canonical_id(&self) -> Option<&str> {
        self.event_id
            .as_deref()
            .or(self.id.as_deref())
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    /// Look up the first tag value matching `key` case-insensitively.
    pub(crate) fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|tag| tag.key.eq_ignore_ascii_case(key))
            .map(|tag| tag.value.trim())
            .filter(|v| !v.is_empty())
    }

    /// Extract typed exception entries from `entries`.
    pub(crate) fn exceptions(&self) -> Vec<SentryExceptionValue> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == "exception")
            .filter_map(|entry| {
                serde_json::from_value::<SentryExceptionEntry>(entry.data.clone()).ok()
            })
            .flat_map(|parsed| parsed.values)
            .collect()
    }

    /// Extract breadcrumb items from `entries`.
    pub(crate) fn breadcrumbs(&self) -> Vec<SentryBreadcrumb> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == "breadcrumbs")
            .filter_map(|entry| {
                serde_json::from_value::<SentryBreadcrumbsEntry>(entry.data.clone()).ok()
            })
            .flat_map(|parsed| parsed.values)
            .collect()
    }

    /// Extract HTTP request entry data when present.
    pub(crate) fn request_entry(&self) -> Option<&Value> {
        self.entries
            .iter()
            .find(|entry| entry.kind == "request")
            .map(|entry| &entry.data)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryEventTag {
    #[serde(default)]
    pub(crate) key: String,
    #[serde(default, deserialize_with = "tag_text")]
    pub(crate) value: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryEventEntry {
    #[serde(default, rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) data: Value,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SentryExceptionEntry {
    #[serde(default)]
    values: Vec<SentryExceptionValue>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryExceptionValue {
    #[serde(default, rename = "type")]
    pub(crate) error_type: Option<String>,
    #[serde(default)]
    pub(crate) value: Option<String>,
    #[serde(default)]
    pub(crate) stacktrace: Option<SentryStacktrace>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryStacktrace {
    #[serde(default)]
    pub(crate) frames: Vec<SentryStackFrame>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryStackFrame {
    #[serde(default)]
    pub(crate) filename: Option<String>,
    #[serde(default, rename = "absPath")]
    pub(crate) abs_path: Option<String>,
    #[serde(default)]
    pub(crate) function: Option<String>,
    #[serde(default, rename = "lineNo")]
    pub(crate) line_no: Option<u64>,
    #[serde(default, rename = "colNo")]
    pub(crate) col_no: Option<u64>,
    #[serde(default, rename = "inApp")]
    pub(crate) in_app: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SentryBreadcrumbsEntry {
    #[serde(default)]
    values: Vec<SentryBreadcrumb>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryBreadcrumb {
    #[serde(default)]
    pub(crate) timestamp: Option<String>,
    #[serde(default)]
    pub(crate) category: Option<String>,
    #[serde(default, rename = "type")]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) level: Option<String>,
    #[serde(default)]
    pub(crate) message: Option<String>,
    #[serde(default)]
    pub(crate) data: Option<Value>,
}
