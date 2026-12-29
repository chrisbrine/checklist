//! Protocol v1 operation registry and strict IPC request parser between
//! `apps/web/desktop-adapter.js` and `DesktopBridge`.

use crate::error::{DesktopError, DesktopResult};
use checklist_wire::browser_write::LARGE_COMMAND_BODY_LIMIT;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

pub use crate::bridge_types::{
    BridgeCapabilities, BridgeEvent, BridgeReply, MAX_REQUEST_NUMBER, PROTOCOL_VERSION,
    parse_view_cursor,
};

const STANDARD_FIELD_BYTES: usize = 8_192;
const PATH_FIELD_BYTES: usize = 16_384;
const PLACE_FIELD_BYTES: usize = 16_384;
const ADMIN_VALUES_BYTES: usize = 65_536;
const BASE64_UPLOAD_FIELD_BYTES: usize = LARGE_COMMAND_BODY_LIMIT.div_ceil(3) * 4;

/// Closed protocol v1 operation set shared by `apps/web/desktop-adapter.js` and `DesktopBridge`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeOperation {
    Open,
    Read,
    Command,
    HttpWrite,
    UploadBytes,
    DownloadBytes,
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
const HTTP_WRITE_FIELDS: &[FieldLimit] = &[
    ("path", PATH_FIELD_BYTES),
    ("project_id", 512),
    ("command_id", 64),
    ("body", LARGE_COMMAND_BODY_LIMIT),
];
const UPLOAD_BYTES_FIELDS: &[FieldLimit] = &[
    ("path", PATH_FIELD_BYTES),
    ("upload_token", 512),
    ("content_type", 256),
    ("bytes_base64", BASE64_UPLOAD_FIELD_BYTES),
];
const DOWNLOAD_BYTES_FIELDS: &[FieldLimit] = &[("path", PATH_FIELD_BYTES), ("range", 64)];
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

const OPERATION_SPECS: &[OperationSpec] = &[
    ("open", BridgeOperation::Open, &[]),
    ("read", BridgeOperation::Read, READ_FIELDS),
    ("command", BridgeOperation::Command, COMMAND_FIELDS),
    ("httpWrite", BridgeOperation::HttpWrite, HTTP_WRITE_FIELDS),
    ("uploadBytes", BridgeOperation::UploadBytes, UPLOAD_BYTES_FIELDS),
    ("downloadBytes", BridgeOperation::DownloadBytes, DOWNLOAD_BYTES_FIELDS),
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

/// Extract a valid correlation number from raw IPC JSON when parsing fails before operation dispatch.
pub(crate) fn fallback_request_number(raw_json: &str, expected_view: Uuid, last_number: u64) -> u64 {
    let default = last_number.saturating_add(1);
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(raw_json) else {
        return default;
    };
    let same_view =
        object.get("view").and_then(Value::as_str) == Some(expected_view.to_string().as_str());
    let same_ver = object.get("version").and_then(Value::as_str) == Some(PROTOCOL_VERSION);
    if !same_view || !same_ver {
        return default;
    }
    let Some(raw_num) = object.get("number").and_then(Value::as_str) else {
        return default;
    };
    match raw_num.parse::<u64>() {
        Ok(number)
            if number.to_string() == raw_num
                && number > last_number
                && number <= MAX_REQUEST_NUMBER =>
        {
            number
        }
        _ => default,
    }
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
        let Some(&limit) = limits
            .iter()
            .find_map(|(name, lim)| (*name == key).then_some(lim))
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
