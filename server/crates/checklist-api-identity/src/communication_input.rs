use crate::identity::StrictJson;
use checklist_store_core::Error;
use checklist_store_runtime::communication::canonical_content;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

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
    normalized: Value,
}

impl CommandArgs<'_> {
    /// For command signing. A rich note binds its canonical companion as JSON text.
    pub fn normalized(&self) -> &Value {
        &self.normalized
    }
}

/// Decode command arguments from the original bytes, rejecting duplicate keys.
pub fn decode_command_args<'a>(method: &'a str, body: &[u8]) -> Result<CommandArgs<'a>, Error> {
    const STANDARD_LIMIT: usize = 256 * 1024;
    const RICH_NOTE_LIMIT: usize = 512 * 1024;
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
        // StrictJson checked all keys for duplicates. Take the companion from the
        // same bytes before its numbers are converted to serde_json::Number.
        let fields: BTreeMap<String, &RawValue> =
            serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
        args["content"] = Value::String(canonical_content(fields["content"])?);
    }
    Ok(CommandArgs {
        method,
        normalized: args,
    })
}
