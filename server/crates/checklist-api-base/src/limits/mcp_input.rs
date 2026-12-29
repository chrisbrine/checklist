use super::{command_body_limit, command_decode_budget, decoded_json_charge, mcp_tool_body_limit};
use crate::framing::JsonFrame;
use axum::body::{Body, Bytes, to_bytes};
use checklist_wire::json_input::mcp::mcp_id_fast_strict;
use serde_json::{Map, Value};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpInputError {
    TooLarge,
    InvalidJson,
}

pub struct McpInput {
    body: McpBody,
    pub charge: usize,
}

enum McpBody {
    Bytes(Bytes),
    Frame(Arc<JsonFrame>),
}

pub type McpEnvelopeFields<'a, 'r> = (&'a str, Option<&'r Value>, Option<&'a str>);

impl McpInput {
    pub fn from_frame(frame: Arc<JsonFrame>, limit: usize) -> Result<Self, McpInputError> {
        let charge = frame.decoded_charge();
        if frame.as_bytes().len() > limit || charge > command_decode_budget(limit) {
            return Err(McpInputError::TooLarge);
        }
        Ok(Self {
            body: McpBody::Frame(frame),
            charge,
        })
    }

    fn as_str(&self) -> Result<&str, McpInputError> {
        match &self.body {
            McpBody::Bytes(b) => std::str::from_utf8(b).map_err(|_| McpInputError::InvalidJson),
            McpBody::Frame(f) => Ok(f.as_str()),
        }
    }

    fn len(&self) -> usize {
        match &self.body {
            McpBody::Bytes(b) => b.len(),
            McpBody::Frame(f) => f.as_bytes().len(),
        }
    }

    fn prevalidated(&self) -> bool {
        matches!(self.body, McpBody::Frame(_))
    }

    pub(super) fn enforce_limit(
        &self,
        method: Option<&str>,
        tool: Option<&str>,
    ) -> Result<(), McpInputError> {
        let limit = if method == Some("tools/call") {
            mcp_tool_body_limit(tool.unwrap_or_default())
        } else {
            command_body_limit("")
        };
        if self.len() > limit || self.charge > command_decode_budget(limit) {
            return Err(McpInputError::TooLarge);
        }
        Ok(())
    }

    fn parse_val(
        &self,
        src: &str,
        strict: &impl Fn(&str) -> Option<Value>,
    ) -> Result<Value, McpInputError> {
        (if self.prevalidated() {
            serde_json::from_str(src).ok()
        } else {
            strict(src)
        })
        .ok_or(McpInputError::InvalidJson)
    }

    fn fallback(
        &self,
        text: &str,
        has_params: bool,
        strict: &impl Fn(&str) -> Option<Value>,
    ) -> Result<Value, McpInputError> {
        let req = strict(text).ok_or(McpInputError::InvalidJson)?;
        self.enforce_limit(req["method"].as_str(), req["params"]["name"].as_str())?;
        Ok(if has_params {
            req["params"].clone()
        } else {
            Value::Object(Map::new())
        })
    }

    pub fn parse_mcp<'a, R>(
        &'a self,
        parse_envelope: impl FnOnce(&'a str) -> Option<R>,
        inspect: impl for<'r> FnOnce(&'r R) -> McpEnvelopeFields<'a, 'r>,
        parse_strict: impl Fn(&str) -> Option<Value>,
    ) -> Result<Option<(R, Value)>, McpInputError> {
        let text = self.as_str()?;
        let Some(rpc) = parse_envelope(text) else {
            let req = self.parse_val(text, &parse_strict)?;
            self.enforce_limit(req["method"].as_str(), req["params"]["name"].as_str())?;
            return Ok(None);
        };
        let (method, id, raw_params) = inspect(&rpc);
        if !self.prevalidated() && !mcp_id_fast_strict(text, id, raw_params) {
            return Ok(Some((
                rpc,
                self.fallback(text, raw_params.is_some(), &parse_strict)?,
            )));
        }
        let params = match raw_params {
            Some(raw) => self.parse_val(raw, &parse_strict)?,
            None => Value::Object(Map::new()),
        };
        self.enforce_limit(Some(method), params["name"].as_str())?;
        Ok(Some((rpc, params)))
    }
}

pub async fn read_mcp_body(body: Body, limit: usize) -> Result<McpInput, McpInputError> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| McpInputError::TooLarge)?;
    let charge = decoded_json_charge(&bytes, command_decode_budget(limit))
        .map_err(|_| McpInputError::TooLarge)?;
    Ok(McpInput {
        body: McpBody::Bytes(bytes),
        charge,
    })
}
