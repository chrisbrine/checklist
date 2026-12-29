//! Sentry API v0 issue, comment, activity and attachment DTOs.

use serde::Deserialize;
use serde_json::Value;

fn string_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::String(text) if !text.trim().is_empty() => Ok(text),
        Value::Number(id) if id.is_u64() => Ok(id.to_string()),
        _ => Err(serde::de::Error::custom("expected Sentry identifier")),
    }
}

/// Sentry issue object returned by list and detail endpoints.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryIssue {
    #[serde(deserialize_with = "string_id")]
    pub(crate) id: String,
    #[serde(default, rename = "shortId")]
    pub(crate) short_id: String,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default, deserialize_with = "super::event::null_default")]
    pub(crate) culprit: String,
    #[serde(default)]
    pub(crate) permalink: Option<String>,
    #[serde(default)]
    pub(crate) level: Option<String>,
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) substatus: Option<String>,
    #[serde(default)]
    pub(crate) platform: Option<String>,
    #[serde(default, rename = "firstSeen")]
    pub(crate) first_seen: Option<String>,
    #[serde(default, rename = "lastSeen")]
    pub(crate) last_seen: Option<String>,
    #[serde(default)]
    pub(crate) count: Option<Value>,
    #[serde(default, rename = "userCount")]
    pub(crate) user_count: Option<u64>,
    #[serde(default, rename = "numComments")]
    pub(crate) num_comments: Option<u64>,
    #[serde(default, rename = "assignedTo")]
    pub(crate) assigned_to: Option<SentryAssignee>,
    #[serde(default)]
    pub(crate) metadata: Option<SentryIssueMetadata>,
    #[serde(default, rename = "firstRelease")]
    pub(crate) first_release: Option<SentryReleaseRef>,
    #[serde(default, rename = "lastRelease")]
    pub(crate) last_release: Option<SentryReleaseRef>,
    #[serde(default, deserialize_with = "super::event::null_default")]
    pub(crate) tags: Vec<SentryIssueTagSummary>,
    #[serde(default, deserialize_with = "super::event::null_default")]
    pub(crate) activity: Vec<SentryActivity>,
}

impl SentryIssue {
    /// Parse Sentry's `count` field (serialized as either string `"42"` or integer `42`).
    pub(crate) fn event_count(&self) -> Option<u64> {
        match self.count.as_ref()? {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.trim().parse::<u64>().ok(),
            _ => None,
        }
    }

    /// Best-available release version string from `lastRelease` or `firstRelease`.
    pub(crate) fn release_version(&self) -> Option<&str> {
        self.last_release
            .as_ref()
            .and_then(SentryReleaseRef::version)
            .or_else(|| {
                self.first_release
                    .as_ref()
                    .and_then(SentryReleaseRef::version)
            })
    }

    /// True when Sentry reports this issue as currently unresolved and regressed.
    pub(crate) fn is_native_regression(&self) -> bool {
        self.status.eq_ignore_ascii_case("unresolved")
            && self
                .substatus
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("regressed"))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryIssueMetadata {
    #[serde(default, rename = "type")]
    pub(crate) error_type: Option<String>,
    #[serde(default)]
    pub(crate) value: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum SentryReleaseRef {
    String(String),
    Object {
        #[serde(default)]
        version: Option<String>,
    },
}

impl SentryReleaseRef {
    pub(crate) fn version(&self) -> Option<&str> {
        match self {
            Self::String(s) if !s.trim().is_empty() => Some(s.trim()),
            Self::Object { version } => version.as_deref().map(str::trim).filter(|v| !v.is_empty()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryAssignee {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) email: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryIssueTagSummary {
    #[serde(default)]
    pub(crate) key: String,
    #[serde(
        default,
        rename = "topValues",
        deserialize_with = "super::event::null_default"
    )]
    pub(crate) top_values: Vec<SentryTagTopValue>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryTagTopValue {
    #[serde(default)]
    pub(crate) value: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryActivity {
    #[serde(default, rename = "type")]
    pub(crate) kind: String,
    #[serde(default, rename = "dateCreated")]
    pub(crate) date_created: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<SentryUserBrief>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryUserBrief {
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) username: Option<String>,
    #[serde(default)]
    pub(crate) email: Option<String>,
}

/// Issue comment/note returned by `GET/POST /api/0/organizations/{org}/issues/{id}/comments/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryComment {
    #[serde(deserialize_with = "string_id")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) text: Option<String>,
    #[serde(default)]
    pub(crate) data: Option<SentryCommentData>,
    #[serde(default, rename = "dateCreated")]
    pub(crate) date_created: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<SentryUserBrief>,
}

impl SentryComment {
    /// Extract note body from either `data.text` (Sentry activity note shape) or top-level `text`.
    pub(crate) fn body_text(&self) -> &str {
        self.data
            .as_ref()
            .and_then(|d| d.text.as_deref())
            .or(self.text.as_deref())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryCommentData {
    #[serde(default)]
    pub(crate) text: Option<String>,
}

/// Event attachment metadata returned by `/events/{event_id}/attachments/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryAttachment {
    #[serde(deserialize_with = "string_id")]
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) mimetype: Option<String>,
    #[serde(default)]
    pub(crate) size: Option<u64>,
    #[serde(default, alias = "url", rename = "downloadUrl")]
    pub(crate) download_url: Option<String>,
}
