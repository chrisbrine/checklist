use super::super::{
    LiveBinding,
    source::{CaptureFailure, receipt_failure, refusal},
    source_upload::{object_command, send_put, transfer_request},
};
use super::{Asset, LocalInput, StagedFile};
use crate::commands::{Digest, Session, canonical_id};
use reqwest::header;
use serde_json::{Value, json};
use std::io;

impl LocalInput {
    pub(super) async fn put(
        &self,
        asset: Asset,
        session: &Session,
        (file, size, digest): (StagedFile, u64, Digest),
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<(String, String), CaptureFailure> {
        let kind = match asset {
            Asset::Attachment => "attachment",
            Asset::Icon => "project_icon",
        };
        let path = ["v1", "projects", &self.project, "uploads"];
        let reserved = object_command(
            session,
            &path,
            json!({
                "task_id":self.task,"kind":kind,"name":self.name,"size":size,"sha256":digest,
            }),
            check,
        )
        .await?;
        if let Some(id) = checklist_client_transport::object::unavailable_receipt_id(&reserved) {
            return Err(CaptureFailure::ReservationReceiptUnavailable(id, reserved));
        }
        let data = &reserved["data"];
        if reserved["command_outcome"] != "succeeded"
            || data["sha256"] != json!(digest)
            || data["size"] != size
            || data["object_version"] != 1
            || data["state"] != "reserved"
        {
            return Err(receipt_failure(&reserved, "ASSET_UPLOAD_REFUSED"));
        }
        let [Some(upload), Some(object)] = ["upload_id", "object_id"]
            .map(|key| data[key].as_str().filter(|id| canonical_id(id).is_ok()))
        else {
            return Err(refusal("ASSET_UPLOAD_REFUSED"));
        };
        let request = transfer_request(session, &data["transfer"], size, digest, None)?
            .header(header::CONTENT_LENGTH, size)
            .body(file.into_body());
        send_put(request, "ASSET_UPLOAD_REFUSED", check).await?;
        Ok((upload.into(), object.into()))
    }
}
