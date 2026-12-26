//! Cursor state, link filters, mapping config and Draft ticket mapping models.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Duration, OffsetDateTime};

use crate::time_serde;

/// Fixed 5-minute cursor overlap rewind window (§3.3 #4).
pub const CURSOR_OVERLAP_SECONDS: i64 = 300;

/// First-link start mode (§4.4).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartMode {
    #[default]
    AllOpen,
    OnlyNew,
}

/// Checklist ticket kinds matching `checklist-store-tickets`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketKind {
    #[default]
    Work,
    Bug,
    Asset,
    Playtest,
    Question,
}

impl TicketKind {
    /// Wire kind string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Bug => "bug",
            Self::Asset => "asset",
            Self::Playtest => "playtest",
            Self::Question => "question",
        }
    }
}

/// Checklist ticket priority values matching `checklist-store-tickets`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketPriority {
    Urgent,
    High,
    #[default]
    Normal,
    Low,
    None,
}

impl TicketPriority {
    /// Wire priority string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
            Self::None => "none",
        }
    }
}

/// Persisted per-link incremental check cursor (§3.3 #4).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LinkCursorState {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time_serde::option"
    )]
    pub since_timestamp: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

impl LinkCursorState {
    /// Rewind `since_timestamp` by the mandatory 5-minute overlap window (§3.3 #4).
    pub fn effective_since(&self) -> Option<OffsetDateTime> {
        self.since_timestamp
            .map(|ts| ts - Duration::seconds(CURSOR_OVERLAP_SECONDS))
    }
}

/// Optional per-link intake filters (§1.4, §4.1).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LinkFilterConfig {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub levels: Vec<String>,
    #[serde(default)]
    pub include_closed: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Per-link ticket mapping rules passed to `IssueSource::map_item_to_draft` (§1.4, §4.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LinkMappingConfig {
    #[serde(default)]
    pub label_kind_overrides: BTreeMap<String, TicketKind>,
    #[serde(default)]
    pub label_priority_overrides: BTreeMap<String, TicketPriority>,
    #[serde(default)]
    pub default_kind: TicketKind,
    #[serde(default)]
    pub default_priority: TicketPriority,
    #[serde(default)]
    pub extra_tags: Vec<String>,
}

impl Default for LinkMappingConfig {
    fn default() -> Self {
        Self {
            label_kind_overrides: BTreeMap::new(),
            label_priority_overrides: BTreeMap::new(),
            default_kind: TicketKind::Work,
            default_priority: TicketPriority::Normal,
            extra_tags: Vec::new(),
        }
    }
}

/// Structured starter fields populated for imported Draft tickets (§4.2).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BugStarterFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reproduction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

/// Result of mapping an `ExternalItem` to Checklist Draft ticket fields (§1.4, §4.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MappedDraftFields {
    pub title: String,
    pub kind: TicketKind,
    pub priority: TicketPriority,
    pub starter_fields: BugStarterFields,
    pub tags: Vec<String>,
}
