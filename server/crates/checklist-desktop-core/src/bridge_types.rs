//! Protocol v1 capability, reply, event, and cursor types shared by `bridge_protocol`.

use crate::error::{DesktopError, DesktopResult};
use checklist_wire::browser_write::is_writable_action_token;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const PROTOCOL_VERSION: &str = "1";
pub const MAX_REQUEST_NUMBER: u64 = 9_007_199_254_740_991;

/// Capabilities advertised by the native host in response to protocol v1 `open`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeCapabilities {
    pub chrome: String,
    pub actions: Vec<String>,
    pub capabilities: Vec<String>,
    pub requests: Vec<String>,
    pub start: BTreeMap<String, String>,
    pub place: String,
    pub modifier: String,
}

impl BridgeCapabilities {
    pub fn validate(&self) -> DesktopResult<()> {
        if self.chrome != "host" && self.chrome != "app" {
            return Err(DesktopError::InvalidConfig("invalid desktop chrome mode"));
        }
        if self.modifier != "⌘" && self.modifier != "Ctrl" {
            return Err(DesktopError::InvalidConfig("modifier must be ⌘ or Ctrl"));
        }
        if !self
            .actions
            .iter()
            .all(|token| is_writable_action_token(token))
        {
            return Err(DesktopError::ScopeDenied(
                "invalid owner action advertised by desktop host",
            ));
        }
        Ok(())
    }

    pub fn allows_action(&self, method: &str) -> bool {
        self.actions
            .iter()
            .any(|token| token == "*" || token == method)
    }
}

/// Protocol v1 reply envelope serialized back to `desktop-adapter.js`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BridgeReply {
    pub view: String,
    pub version: String,
    pub number: String,
    pub ok: bool,
    #[serde(flatten)]
    pub data: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BridgeReply {
    pub fn success(view: Uuid, number: u64, data: Map<String, Value>) -> Self {
        Self {
            view: view.to_string(),
            version: PROTOCOL_VERSION.to_owned(),
            number: number.to_string(),
            ok: true,
            data,
            error_code: None,
            error: None,
        }
    }

    pub fn failure(view: Uuid, number: u64, error: &DesktopError) -> Self {
        Self {
            view: view.to_string(),
            version: PROTOCOL_VERSION.to_owned(),
            number: number.to_string(),
            ok: false,
            data: Map::new(),
            error_code: Some(error.code().to_owned()),
            error: Some(error.to_string()),
        }
    }

    pub fn to_json(&self) -> DesktopResult<String> {
        serde_json::to_string(self)
            .map_err(|_| DesktopError::InvalidProtocol("reply serialization failed"))
    }
}

/// Protocol v1 host-to-page SSE frame delivered to `globalThis.checklistDesktop.event(frame)`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BridgeEvent {
    pub view: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classes: Option<Vec<String>>,
}

/// Extract the numeric view sequence from a `view_<n>` cursor string bounded by `current`.
pub fn parse_view_cursor(cursor: &str, current: u64) -> DesktopResult<u64> {
    let suffix = cursor
        .strip_prefix("view_")
        .ok_or(DesktopError::InvalidProtocol("invalid view cursor prefix"))?;
    let position = suffix
        .parse::<u64>()
        .map_err(|_| DesktopError::InvalidProtocol("invalid view cursor number"))?;
    if position.to_string() != suffix || position > current {
        return Err(DesktopError::InvalidProtocol("view cursor out of bounds"));
    }
    Ok(position)
}
