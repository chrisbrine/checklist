//! Per-link write-back configuration parsed from `integration_links.write_back_config` (§6.1–§6.2).

use checklist_integration_core::{
    IntegrationProviderManifest, ProviderCapabilities, ResolvePreference,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Outbound comment text selection style configured per link (§6.2).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentStyle {
    /// Use the reviewed `external_note` when present, else safe fixed template text.
    #[default]
    AgentNoteOrFixed,
    /// Always use the safe fixed template text, ignoring `external_note`.
    FixedOnly,
}

/// Typed write-back options stored in `checklist.integration_links.write_back_config` (§6.1–§6.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WriteBackConfig {
    /// Close (code host) or resolve (error monitor) the external item when the ticket reaches Done.
    pub close_on_done: bool,
    /// Post a comment on the external item when the ticket is Canceled (default `true`).
    pub comment_on_cancel: bool,
    /// Close the external item as not planned when the ticket is Canceled (default `false`).
    pub close_on_cancel: bool,
    /// Optional explicit override for reopening/unresolving Checklist's own close on Reopen.
    /// When `None`, follows `close_on_done || close_on_cancel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reopen_on_reopen: Option<bool>,
    /// Comment text policy (`agent_note_or_fixed` or `fixed_only`).
    #[serde(default)]
    pub comment_style: CommentStyle,
    /// Preferred Sentry resolve mode (`in_commit`, `in_next_release`, or `plain`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_preference: Option<ResolvePreference>,
}

impl Default for WriteBackConfig {
    fn default() -> Self {
        Self {
            close_on_done: true,
            comment_on_cancel: true,
            close_on_cancel: false,
            reopen_on_reopen: None,
            comment_style: CommentStyle::AgentNoteOrFixed,
            resolve_preference: None,
        }
    }
}

impl WriteBackConfig {
    /// Parse link JSON into typed `WriteBackConfig`, honoring provider action aliases
    /// (`close_on_done` / `resolve_on_done`, `reopen_on_reopen` / `unresolve_on_reopen`).
    pub fn from_link_value(value: &Value) -> Self {
        let Some(map) = value.as_object() else {
            return Self::default();
        };
        let defaults = Self::default();
        let close_on_done = parse_close_on_done(map, defaults.close_on_done);
        let comment_on_cancel = map
            .get("comment_on_cancel")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.comment_on_cancel);
        let close_on_cancel = map
            .get("close_on_cancel")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.close_on_cancel);
        let reopen_on_reopen = map
            .get("reopen_on_reopen")
            .or_else(|| map.get("unresolve_on_reopen"))
            .and_then(Value::as_bool);
        let comment_style = map
            .get("comment_style")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(defaults.comment_style);
        let resolve_preference = map
            .get("resolve_preference")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok());
        Self {
            close_on_done,
            comment_on_cancel,
            close_on_cancel,
            reopen_on_reopen,
            comment_style,
            resolve_preference,
        }
    }

    /// True when reopening a ticket should undo a prior Checklist close/resolve (§6.1).
    pub const fn allows_reopen(&self) -> bool {
        match self.reopen_on_reopen {
            Some(explicit) => explicit,
            None => self.close_on_done || self.close_on_cancel,
        }
    }
}

fn parse_close_on_done(map: &serde_json::Map<String, Value>, default: bool) -> bool {
    if let Some(val) = map.get("close_on_done").and_then(Value::as_bool) {
        return val;
    }
    if let Some(val) = map.get("resolve_on_done").and_then(Value::as_bool) {
        return val;
    }
    if let Some(mode) = map.get("on_done").and_then(Value::as_str) {
        return !matches!(mode, "none" | "disabled" | "skip");
    }
    default
}

pub fn default_write_back_config(m: &IntegrationProviderManifest) -> Value {
    let mut map: serde_json::Map<String, Value> = m
        .actions
        .iter()
        .map(|a| (a.id.clone(), Value::Bool(a.default_enabled)))
        .collect();
    map.insert("comment_style".to_owned(), json!("agent_note_or_fixed"));
    Value::Object(map)
}

pub fn bool_option_allowed(c: ProviderCapabilities, k: &str) -> Option<bool> {
    Some(match k {
        "close_on_done" => c.close || c.resolve,
        "resolve_on_done" => c.resolve,
        "comment_on_cancel" => c.comment,
        "close_on_cancel" => c.close_not_planned || c.close,
        "reopen_on_reopen" => c.reopen || c.unresolve,
        "unresolve_on_reopen" => c.unresolve,
        _ => return None,
    })
}
