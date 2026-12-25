//! Scoped agent read for a single Human Request and its responses (CL-709).

use checklist_api_registry_core::RegistryCore;
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::CommunicationRead;
use serde_json::{Value, json};

pub(crate) async fn read_human_request(
    core: &RegistryCore,
    access: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let project = required_identifier(args, "project_id")?;
    let request = required_identifier(args, "request_id")?;
    let query = CommunicationRead::Request { project, request };
    core.communication_json(access, query).await
}

fn required_identifier<'a>(args: &'a Value, field: &'static str) -> Result<&'a str, ReadError> {
    args[field]
        .as_str()
        .filter(|value| identifier_valid(value))
        .ok_or_else(|| {
            ReadError::Rule(
                "INVALID_INPUT",
                json!({"field": field, "expected": "non-empty valid identifier"}),
            )
        })
}
