use crate::{
    Error,
    command::{COMMAND_ADMISSION, validate_name},
    source::failure::{CaptureFailure, invalid_field},
};
use checklist_domain::{authority::FILE_SCOPE_PROOF_META, identity::Digest};
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub const COMMAND_ID: &str = "checklist/command-id";

const BROKER_PROOF: &str = "the trusted broker supplies command admission and file scope proof";

/// Name the argument that `ToolIntent::parse` refused.
pub fn intent_failure(error: Error) -> CaptureFailure {
    if error == Error::Invalid(BROKER_PROOF) {
        return invalid_field("_meta", "no command admission or file scope proof");
    }
    invalid_field("command_id", "one UUID, or omit it for a new command")
}

pub struct ToolIntent {
    pub name: String,
    pub logical_args: Map<String, Value>,
    pub arg_field: Option<Value>,
    pub prior_id: Option<Uuid>,
}

impl ToolIntent {
    pub fn parse(params: &mut Value) -> Result<Self, Error> {
        let name = params["name"]
            .as_str()
            .ok_or(Error::Invalid("missing tool name"))?
            .to_owned();
        validate_name(&name)?;
        if params.get("arguments").is_none() {
            params["arguments"] = json!({});
        }
        let mut logical_args = params["arguments"]
            .as_object()
            .ok_or(Error::Invalid("expected tool arguments object"))?
            .clone();
        if [COMMAND_ADMISSION, FILE_SCOPE_PROOF_META]
            .iter()
            .any(|name| params["_meta"].get(*name).is_some())
        {
            return Err(Error::Invalid(BROKER_PROOF));
        }
        let arg_field = logical_args.remove("command_id");
        let meta_field = params["_meta"].get(COMMAND_ID);
        let arg_id = existing_id(arg_field.as_ref())?;
        let meta_id = existing_id(meta_field)?;
        if let (Some(argument), Some(meta)) = (arg_id, meta_id)
            && argument != meta
        {
            return Err(Error::Invalid("command ID fields disagree"));
        }
        Ok(Self {
            name,
            logical_args,
            arg_field,
            prior_id: arg_id.or(meta_id),
        })
    }
}

pub fn place_id(params: &mut Value, id_in_arguments: bool, argument: Option<Value>, command: Uuid) {
    let old_meta = params["_meta"].get(COMMAND_ID).cloned();
    if let Some(meta) = params["_meta"].as_object_mut() {
        meta.remove(COMMAND_ID);
    }
    let args = params["arguments"]
        .as_object_mut()
        .expect("validated arguments object");
    args.remove("command_id");
    let value = argument.or(old_meta).unwrap_or_else(|| json!(command));
    if id_in_arguments {
        args.insert("command_id".into(), value);
    } else {
        params["_meta"][COMMAND_ID] = value;
    }
}

pub fn existing_id(id: Option<&Value>) -> Result<Option<Uuid>, Error> {
    id.map(|id| {
        id.as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(Error::Invalid("invalid command UUID"))
    })
    .transpose()
}

pub fn intent_digest(name: &str, args: &Map<String, Value>) -> Result<Digest, Error> {
    Digest::canonical(&(name, args)).map_err(|_| Error::Invalid("invalid intent arguments"))
}
