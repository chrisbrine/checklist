//! 3I mounts these fragments on the common project command/query envelope.

#[cfg(feature = "difftest-fixture")]
use crate::identity::StrictJson;
use checklist_domain::project_transfer::Method;
use checklist_store_admission::Receipt;
use checklist_store_core::AuthError;
#[cfg(feature = "difftest-fixture")]
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::{identity::Mutation, project_transfer::ProjectTransfer};
use serde_json::Value;

pub const OWNER_COMMANDS: &[Method] = &[
    Method::Preview,
    Method::Commit,
    Method::Rollback,
    Method::Export,
];
pub const WORKER_COMMANDS: &[Method] = &[Method::Preview, Method::Commit, Method::Rollback];
pub const QUERIES: &[Method] = &[Method::Receipt];

#[cfg(feature = "difftest-fixture")]
pub fn decode_arguments(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() > 16 * 1024 {
        return Err(Error::InvalidInput);
    }
    let StrictJson(value) = serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput)?;
    if !value.is_object() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

pub async fn submit<'a>(
    service: &'a ProjectTransfer,
    access: &'a str,
    project: &'a str,
    method: Method,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> Result<Receipt, ReadError> {
    service
        .submit(access, project, method, args, mutation)
        .await
}

pub async fn receipt(
    service: &ProjectTransfer,
    access: &str,
    project: &str,
    args: &Value,
) -> Result<Value, AuthError> {
    service.receipt(access, project, args).await
}
