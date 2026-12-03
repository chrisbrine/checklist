//! Package 3I mounts this fragment on the shared command and query envelopes.

#[cfg(feature = "difftest-fixture")]
use crate::identity::StrictJson;
use checklist_domain::backup_records::Method;
use checklist_store_admission::Receipt;
use checklist_store_core::AuthError;
#[cfg(feature = "difftest-fixture")]
use checklist_store_core::Error;
#[cfg(feature = "difftest-fixture")]
use checklist_store_records::backup_records::validation::validate;
use checklist_store_runtime::{backup_records::BackupRecords, identity::Mutation};
use serde_json::Value;

pub const OWNER_COMMANDS: &[Method] = &[
    Method::Create,
    Method::Pin,
    Method::PrunePreview,
    Method::Prune,
    Method::IncompletePreview,
    Method::IncompleteRetire,
    Method::RetentionSet,
    Method::RestorePreview,
    Method::RestoreCreate,
];
pub const WORKER_COMMANDS: &[Method] = &[
    Method::Create,
    Method::IncompletePreview,
    Method::IncompleteRetire,
    Method::ApplyAnswer,
];
pub const OWNER_QUERIES: &[Method] = &[Method::RetentionGet, Method::RetentionStatus];

/// RetentionSet binds the exact installation count to the owner's signed
/// command. The shared envelope must pass the body and signature unchanged.
#[cfg(feature = "difftest-fixture")]
pub fn decode_arguments(method: Method, body: &[u8]) -> Result<Value, Error> {
    if body.len() > 16 * 1024 {
        return Err(Error::InvalidInput);
    }
    let StrictJson(args) = serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
    validate(method, &args)?;
    Ok(args)
}

pub async fn submit<'a>(
    service: &'a BackupRecords,
    access: &'a str,
    project: Option<&'a str>,
    method: Method,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> Result<Receipt, AuthError> {
    service
        .submit(access, project, method, args, mutation)
        .await
}

pub async fn read(
    service: &BackupRecords,
    access: &str,
    project: Option<&str>,
    method: Method,
) -> Result<Value, AuthError> {
    service.read(access, project, method).await
}

/// GET /v1/backups/{backup_id}. Opaque backup IDs never resolve to locators.
pub async fn receipt(
    service: &BackupRecords,
    access: &str,
    backup_id: &str,
) -> Result<Value, AuthError> {
    service.receipt(access, backup_id).await
}
