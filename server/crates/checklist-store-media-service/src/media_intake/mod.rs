mod operations;
mod selection;
pub use operations::{apply_operation, submit};
pub use selection::{PrepareInput, prepare_selected};

use checklist_store_admission::{Caller, Scope};
use checklist_store_core::{Error, Primary};
use checklist_store_media_authoring::Admission;
use checklist_store_media_intake::{self as engine, Method, SelectionRows};
use ring::hmac;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// In-memory preparation bound to one exact command, caller and grant.
pub struct PreparedSelection {
    command: String,
    binding: Value,
    intent: checklist_store_admission::CommandDigest,
    rows: SelectionRows,
}

pub struct OperationInput<'a> {
    pub method: Method,
    pub scope: Scope<'a>,
    pub caller: Caller<'a>,
    pub args: &'a Value,
    pub command_id: &'a str,
    pub proof: Option<Uuid>,
    pub selection: Option<&'a PreparedSelection>,
}

#[derive(Clone, Copy)]
pub struct ExecutionContext<'a> {
    pub primary: &'a Primary,
    pub key_version: i32,
    pub authoring_key: &'a hmac::Key,
    pub cursor_key: &'a ring::aead::LessSafeKey,
}

impl ExecutionContext<'_> {
    pub fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        crate::media_authoring::binding(
            caller,
            scope,
            proof,
            self.primary.identity().incarnation,
            self.key_version,
            self.authoring_key,
        )
    }
}

pub struct Work<'a> {
    pub method: Method,
    pub project: &'a str,
    pub args: &'a Value,
    pub command_id: &'a str,
}

pub use crate::media_authoring::scope;

mod access;
pub use access::MediaIntake;

use checklist_object_operations::{
    backend::{BucketNames, Maintenance, Signer},
    s3::Bucket,
};
use engine::OriginalRead;
use std::sync::Arc;

pub struct MediaObjects {
    inner: engine::MediaObjects,
}

impl MediaObjects {
    pub fn new(
        maintenance: Arc<Maintenance>,
        bucket: Bucket,
        buckets: BucketNames,
        signer: Option<Signer>,
    ) -> Self {
        Self {
            inner: engine::MediaObjects::new(maintenance, bucket, buckets, signer),
        }
    }

    pub async fn verify_approval(
        &self,
        attachment: &checklist_store_identity_service::assembly::attachment_sources::ApprovalAttachment,
    ) -> bool {
        self.inner
            .verify_approval(
                &attachment.bucket,
                &attachment.key,
                attachment.size,
                &attachment.digest,
            )
            .await
    }
}
