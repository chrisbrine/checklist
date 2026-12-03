//! 3I mounts these fragments on the common command and query envelope.

use crate::identity::StrictJson;
use checklist_domain::retention_records::Method;
use checklist_store::{
    Error,
    admission::Receipt,
    identity::Mutation,
    retention_records::{Retention, RetentionError},
};
use serde_json::Value;

pub const OWNER_COMMANDS: &[Method] = &[
    Method::PurgePreview,
    Method::Purge,
    Method::ArchivePreview,
    Method::ArchiveWithCleanup,
    Method::ArchiveSettings,
    Method::CleanupCancel,
    Method::CleanupRetry,
];

pub const WORKER_COMMANDS: &[Method] = &[
    Method::ArchivePreview,
    Method::ArchiveWithCleanup,
    Method::ArchiveSettings,
    Method::CleanupCancel,
    Method::CleanupRetry,
];

pub const QUERIES: &[Method] = &[
    Method::CleanupList,
    Method::CleanupGet,
    Method::CleanupReceipts,
];

/// Archive cleanup extends the existing task_archive entry. Other archive
/// actions keep the ticket component's ordinary synchronous route.
pub fn command(method: &str, args: &Value) -> Option<Method> {
    OWNER_COMMANDS.iter().copied().find(|entry| {
        entry.name() == method
            && (*entry != Method::ArchiveWithCleanup
                || (args["cleanup"] == true && args.get("action").is_none_or(|v| v == "archive")))
    })
}

pub fn decode_arguments(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() > 16 * 1024 {
        return Err(Error::InvalidInput);
    }
    let StrictJson(args) = serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput)?;
    if !args.is_object() {
        return Err(Error::InvalidInput);
    }
    Ok(args)
}

pub async fn submit<'a>(
    service: &'a Retention,
    access: &'a str,
    project: &'a str,
    method: Method,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> Result<Receipt, RetentionError> {
    service
        .submit(access, project, method, args, mutation)
        .await
}

pub async fn read(
    service: &Retention,
    access: &str,
    project: &str,
    method: Method,
    args: &Value,
) -> Result<Value, RetentionError> {
    service.read(access, project, method, args).await
}
