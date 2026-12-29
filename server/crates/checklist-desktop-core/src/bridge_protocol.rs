//! Protocol v1 message parsing, capability validation, and reply/event framing between
//! `apps/web/desktop-adapter.js` and `DesktopBridge`.

use crate::error::{DesktopError, DesktopResult};
use checklist_wire::browser_write::{LARGE_COMMAND_BODY_LIMIT, is_writable_action_token};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const PROTOCOL_VERSION: &str = "1";
pub const MAX_REQUEST_NUMBER: u64 = 9_007_199_254_740_991;
const STANDARD_FIELD_BYTES: usize = 8_192;
const PATH_FIELD_BYTES: usize = 16_384;
const PLACE_FIELD_BYTES: usize = 16_384;
const ADMIN_VALUES_BYTES: usize = 65_536;

/// Closed protocol v1 operation set understood by `DesktopBridge`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeOperation {
    Open,
    Read,
    Command,
    Subscribe,
    Unsubscribe,
    Forgot,
    Place,
    Failed,
    AdminRead,
    AdminDraft,
    AdminPropose,
    HostPickFiles,
    HostReveal,
    HostClipboard,
    HostNotify,
    HostUpdateStatus,
    HostUpdateAction,
    HostWindowGeometry,
    UploadTransfer,
    DownloadTransfer,
}

type FieldLimit = (&'static str, usize);
type OperationSpec = (&'static str, BridgeOperation, &'static [FieldLimit]);

const READ_FIELDS: &[FieldLimit] = &[("path", PATH_FIELD_BYTES), ("validator", STANDARD_FIELD_BYTES)];
const COMMAND_FIELDS: &[FieldLimit] = &[
    ("method", 128),
    ("project_id", 512),
    ("command_id", 64),
    ("body", LARGE_COMMAND_BODY_LIMIT),
];
const CURSOR_FIELDS: &[FieldLimit] = &[("after", STANDARD_FIELD_BYTES)];
const ADMIN_READ_FIELDS: &[FieldLimit] = &[("area", 16), ("schema", 4)];
const ADMIN_DRAFT_FIELDS: &[FieldLimit] = &[
    ("area", 16),
    ("schema", 4),
    ("snapshot", 64),
    ("control", 64),
    ("values", ADMIN_VALUES_BYTES),
];
const ADMIN_PROPOSE_FIELDS: &[FieldLimit] = &[
    ("area", 16),
    ("schema", 4),
    ("snapshot", 64),
    ("control", 64),
];
const UPLOAD_FIELDS: &[FieldLimit] = &[
    ("url", PATH_FIELD_BYTES),
    ("content_type", 256),
    ("body", LARGE_COMMAND_BODY_LIMIT),
];

const OPERATION_SPECS: &[OperationSpec] = &[
    ("open", BridgeOperation::Open, &[]),
    ("read", BridgeOperation::Read, READ_FIELDS),
    ("command", BridgeOperation::Command, COMMAND_FIELDS),
    ("subscribe", BridgeOperation::Subscribe, CURSOR_FIELDS),
    ("unsubscribe", BridgeOperation::Unsubscribe, &[]),
    ("forgot", BridgeOperation::Forgot, CURSOR_FIELDS),
    ("place", BridgeOperation::Place, &[("place", PLACE_FIELD_BYTES)]),
    ("failed", BridgeOperation::Failed, &[]),
    ("admin_read", BridgeOperation::AdminRead, ADMIN_READ_FIELDS),
    ("admin_draft", BridgeOperation::AdminDraft, ADMIN_DRAFT_FIELDS),
    ("admin_propose", BridgeOperation::AdminPropose, ADMIN_PROPOSE_FIELDS),
    ("host_pick_files", BridgeOperation::HostPickFiles, &[("options", STANDARD_FIELD_BYTES)]),
    ("host_reveal", BridgeOperation::HostReveal, &[("handle", 512)]),
    ("host_clipboard", BridgeOperation::HostClipboard, &[("text", ADMIN_VALUES_BYTES)]),
    ("host_notify", BridgeOperation::HostNotify, &[("notice", STANDARD_FIELD_BYTES)]),
    ("host_update_status", BridgeOperation::HostUpdateStatus, &[]),
    ("host_update_action", BridgeOperation::HostUpdateAction, &[("action", STANDARD_FIELD_BYTES)]),
    ("host_window_geometry", BridgeOperation::HostWindowGeometry, &[("geometry", STANDARD_FIELD_BYTES)]),
    ("upload_transfer", BridgeOperation::UploadTransfer, UPLOAD_FIELDS),
    ("download_transfer", BridgeOperation::DownloadTransfer, &[("url", PATH_FIELD_BYTES), ("range", 128)]),
];

impl BridgeOperation {
    pub fn parse(name: &str) -> DesktopResult<Self> {
        OPERATION_SPECS
            .iter()
            .find_map(|(wire, op, _)| (*wire == name).then_some(*op))
            .ok_or(DesktopError::InvalidProtocol("unknown desktop operation"))
    }

    fn field_limits(self) -> &'static [FieldLimit] {
        OPERATION_SPECS
            .iter()
            .find_map(|(_, op, limits)| (*op == self).then_some(*limits))
            .unwrap_or(&[])
    }
}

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

/// Validated protocol v1 request parsed from incoming IPC JSON.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeRequest {
    pub number: u64,
    pub operation: BridgeOperation,
    pub fields: BTreeMap<String, String>,
}

impl BridgeRequest {
    /// Strictly parse a protocol v1 IPC message against exact view UUID and monotonic sequence.
    pub fn parse(raw_json: &str, expected_view: Uuid, last_number: u64) -> DesktopResult<Self> {
        let value: Value = serde_json::from_str(raw_json)
            .map_err(|_| DesktopError::InvalidProtocol("malformed IPC JSON"))?;
        let object = value
            .as_object()
            .ok_or(DesktopError::InvalidProtocol("IPC message must be a JSON object"))?;
        let map = extract_string_fields(object)?;
        validate_envelope_headers(&map, expected_view)?;
        let number = parse_request_number(&map, last_number)?;
        let op_name = map
            .get("operation")
            .ok_or(DesktopError::InvalidProtocol("missing operation"))?;
        let operation = BridgeOperation::parse(op_name)?;
        let fields = validate_operation_fields(&map, operation)?;
        Ok(Self {
            number,
            operation,
            fields,
        })
    }

    pub fn field(&self, name: &str) -> &str {
        self.fields.get(name).map(String::as_str).unwrap_or_default()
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

fn extract_string_fields(object: &Map<String, Value>) -> DesktopResult<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    for (key, value) in object {
        let text = value
            .as_str()
            .ok_or(DesktopError::InvalidProtocol("IPC fields must be strings"))?;
        fields.insert(key.clone(), text.to_owned());
    }
    Ok(fields)
}

fn validate_envelope_headers(
    map: &BTreeMap<String, String>,
    expected_view: Uuid,
) -> DesktopResult<()> {
    if map.get("version").map(String::as_str) != Some(PROTOCOL_VERSION) {
        return Err(DesktopError::InvalidProtocol("unsupported protocol version"));
    }
    if map.get("view").map(String::as_str) != Some(expected_view.to_string().as_str()) {
        return Err(DesktopError::InvalidProtocol("view generation mismatch"));
    }
    Ok(())
}

fn parse_request_number(map: &BTreeMap<String, String>, last_number: u64) -> DesktopResult<u64> {
    let raw = map
        .get("number")
        .ok_or(DesktopError::InvalidProtocol("missing request number"))?;
    let number = raw
        .parse::<u64>()
        .map_err(|_| DesktopError::InvalidProtocol("invalid request number"))?;
    if number.to_string() != *raw || number <= last_number || number > MAX_REQUEST_NUMBER {
        return Err(DesktopError::InvalidProtocol(
            "request number must strictly increase",
        ));
    }
    Ok(number)
}

fn validate_operation_fields(
    map: &BTreeMap<String, String>,
    operation: BridgeOperation,
) -> DesktopResult<BTreeMap<String, String>> {
    let limits = operation.field_limits();
    let mut fields = BTreeMap::new();
    for (key, value) in map {
        if matches!(key.as_str(), "version" | "view" | "number" | "operation") {
            continue;
        }
        let Some(&limit) = limits.iter().find_map(|(name, lim)| (*name == key).then_some(lim))
        else {
            return Err(DesktopError::InvalidProtocol("unexpected IPC field"));
        };
        if value.len() > limit {
            return Err(DesktopError::InvalidProtocol("IPC field exceeds size limit"));
        }
        fields.insert(key.clone(), value.clone());
    }
    if fields.len() != limits.len() {
        return Err(DesktopError::InvalidProtocol("missing required IPC field"));
    }
    Ok(fields)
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
