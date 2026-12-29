use crate::{StrictJson, limits::ByteCounter};
use checklist_domain::communication::rich_content::canonical_content;
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Map, Value, value::RawValue};
use std::borrow::Cow;
use std::collections::BTreeMap;

const STANDARD_LIMIT: usize = 256 * 1024;
const RICH_NOTE_LIMIT: usize = 512 * 1024;

#[derive(Deserialize)]
struct OnlyContent<'a> {
    #[serde(borrow, default)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct McpParamsArgs<'a> {
    #[serde(borrow, default)]
    arguments: Option<&'a RawValue>,
}

/// Extract the exact raw JSON slice of the `arguments` field in MCP `params`
/// without parsing sibling fields.
pub fn mcp_raw_arguments(raw_params: &str) -> Result<&str, Error> {
    let parsed: McpParamsArgs<'_> =
        serde_json::from_str(raw_params).map_err(|_| Error::InvalidInput)?;
    Ok(parsed.arguments.map_or("{}", RawValue::get))
}

pub fn check_command_args(method: &str, args: &Value) -> Result<(), Error> {
    if !args.is_object() {
        return Err(Error::InvalidInput);
    }
    // This check deliberately precedes receipt replay for legacy malformed
    // intents. Its error is never proof that an earlier write did not commit.
    if method == "message_send"
        && let Some(value) = args.get("recipient")
    {
        let checklist_domain::communication::Recipient::Session { session_id } =
            serde_json::from_value(value.clone()).map_err(|_| Error::InvalidInput)?;
        if !checklist_domain::identity::identifier_valid(&session_id) {
            return Err(Error::InvalidInput);
        }
    }
    Ok(())
}

pub struct CommandArgs<'a> {
    pub method: &'a str,
    normalized: Cow<'a, Value>,
}

impl<'a> CommandArgs<'a> {
    /// Wrap already-normalized, already-validated communication arguments without re-parsing or cloning.
    pub fn borrowed(method: &'a str, normalized: &'a Value) -> Result<Self, Error> {
        check_command_args(method, normalized)?;
        Ok(Self {
            method,
            normalized: Cow::Borrowed(normalized),
        })
    }

    /// For command signing. A rich note binds its canonical companion as JSON text.
    pub fn normalized(&self) -> &Value {
        self.normalized.as_ref()
    }
}

/// Extract the raw `content` JSON member without building a map of every field.
fn extract_raw_content(body: &[u8]) -> Result<&RawValue, Error> {
    let parsed: OnlyContent<'_> = serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
    parsed.content.ok_or(Error::InvalidInput)
}

fn stripped_raw_len(raw: &[u8], ignore_revision: bool) -> Result<usize, Error> {
    let mut fields: BTreeMap<String, &RawValue> =
        serde_json::from_slice(raw).map_err(|_| Error::InvalidInput)?;
    fields.remove("command_id");
    fields.remove("project_id");
    if ignore_revision {
        fields.remove("expected_revision");
    }
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, &fields).map_err(|_| Error::InvalidInput)?;
    Ok(counter.0)
}

pub fn normalize_communication_in_place(
    method: &str,
    args: &mut Map<String, Value>,
    raw: &[u8],
    ignore_revision: bool,
) -> Result<(), Error> {
    let has_content = method == "message_send" && args.contains_key("content");
    let limit = if has_content {
        RICH_NOTE_LIMIT
    } else {
        STANDARD_LIMIT
    };
    if raw.len() > limit && stripped_raw_len(raw, ignore_revision)? > limit {
        return Err(Error::InvalidInput);
    }
    if has_content {
        let text = canonical_content(extract_raw_content(raw)?)?;
        args.insert("content".into(), Value::String(text));
    }
    Ok(())
}

/// Decode command arguments from the original bytes, rejecting duplicate keys.
pub fn decode_command_args<'a>(method: &'a str, body: &[u8]) -> Result<CommandArgs<'a>, Error> {
    let limit = if method == "message_send" {
        RICH_NOTE_LIMIT
    } else {
        STANDARD_LIMIT
    };
    if body.len() > limit {
        return Err(Error::InvalidInput);
    }
    let StrictJson(mut args) = serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
    if body.len() > STANDARD_LIMIT && args.get("content").is_none() {
        return Err(Error::InvalidInput);
    }
    check_command_args(method, &args)?;
    if method == "message_send" && args.get("content").is_some() {
        args["content"] = Value::String(canonical_content(extract_raw_content(body)?)?);
    }
    Ok(CommandArgs {
        method,
        normalized: Cow::Owned(args),
    })
}
