//! Scoped agent read for a single Human Request and its responses (CL-709).

use super::super::super::Registry;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
use serde_json::{Value, json};

impl Registry {
    pub(super) async fn read_communication_json(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
    ) -> Result<Value, ReadError> {
        let CommunicationProjection::Json(data) = self
            .0
            .config
            .identity
            .communication_read(access, query)
            .await?
        else {
            return Err(Error::Conflict.into());
        };
        Ok(data)
    }

    pub(super) async fn read_human_request(
        &self,
        access: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let project = required_identifier(args, "project_id")?;
        let request = required_identifier(args, "request_id")?;
        self.read_communication_json(access, CommunicationRead::Request { project, request })
            .await
    }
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
