//! Temporary source include for the object-lifecycle admission fixture.

use axum::extract::Request;
use checklist_api::object_routes::admit_commit;
pub(crate) use checklist_api::object_routes::{ATTACHMENT_METADATA_PATH, router};
use checklist_objects::versions::Objects;
use checklist_store::{admission::Receipt, identity::IdentityService};
use std::sync::Arc;
use uuid::Uuid;

pub(crate) async fn admit_upload(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    project: String,
    upload: Uuid,
    request: Request,
) -> Result<Receipt, String> {
    let (parts, body) = request.into_parts();
    admit_commit(identity, objects, project, upload, &parts, body)
        .await
        .map(|admitted| admitted.receipt)
        .map_err(|failure| failure.code)
}
