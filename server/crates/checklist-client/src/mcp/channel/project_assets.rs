use super::super::request_limits::check_asset_forward_size;
use super::{
    LiveBinding, SourceCapture,
    local_asset::{Asset, put},
    source::{CaptureFailure, invalid_field, refusal},
    source_upload::complete_upload,
};
use crate::commands::Session;
use checklist_client_transport::mcp::{
    asset_input::stage_workspace_file,
    project_asset::{WorkspaceFile, take_import_file, take_media_files},
};
use checklist_domain::{identity::identifier_valid, media_intake::MAX_SELECTED_BYTES};
use serde_json::{Map, Value, json};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

struct ProjectFiles<'a> {
    asset: Asset,
    source: &'a Arc<dyn SourceCapture>,
    session: &'a Session,
    project: String,
    deadline: Instant,
}

pub(super) async fn stage(
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    session: &Session,
    (mut args, request): (Map<String, Value>, &Value),
    (deadline, check): (
        Instant,
        &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    let project = parse_id(args.get("project_id"))
        .ok_or_else(|| invalid_field("project_id", "the enrolled project ID"))?;
    let files = ProjectFiles {
        asset,
        source,
        session,
        project: project.into(),
        deadline,
    };
    let placeholder = json!(Uuid::nil());
    if matches!(asset, Asset::Media) {
        let sources = take_media_files(&mut args, &placeholder)?;
        check_asset_forward_size(request, json!(args))?;
        files
            .media(&mut args, sources, MAX_SELECTED_BYTES, check)
            .await?;
    } else {
        let file = take_import_file(&mut args)?;
        args.insert("staged_upload".into(), placeholder);
        check_asset_forward_size(request, json!(args))?;
        let (upload, _, _) = files.publish(file, None, asset.max_bytes(), check).await?;
        args["staged_upload"] = json!(upload);
    }
    Ok(Value::Object(args))
}

impl ProjectFiles<'_> {
    async fn media(
        &self,
        args: &mut Map<String, Value>,
        sources: Vec<(usize, WorkspaceFile)>,
        mut remaining: u64,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<(), CaptureFailure> {
        let round = parse_id(args.get("round_id")).ok_or_else(invalid_round)?;
        let task = self.round_ticket(round, check).await?;
        for (index, file) in sources {
            let (_, object, size) = self
                .publish(file, task.as_deref(), remaining, check)
                .await?;
            remaining -= size;
            args["sources"][index]["object_id"] = json!(object);
        }
        Ok(())
    }

    async fn round_ticket(
        &self,
        round: &str,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Option<String>, CaptureFailure> {
        let request = self.session.request_with_query(
            reqwest::Method::GET,
            &["v1", "queries", "media_round_get"],
            &[
                ("project_id".into(), self.project.clone()),
                ("round_id".into(), round.into()),
                ("limit".into(), "1".into()),
            ],
        );
        let data: Value = check.send(crate::commands::read_success(request)).await?;
        if data["project_id"] != self.project || data["id"] != round || data["state"] != "draft" {
            return Err(invalid_round());
        }
        match data.get("task_id") {
            None | Some(Value::Null) => Ok(None),
            value => parse_id(value)
                .map(|id| Some(id.into()))
                .ok_or_else(invalid_round),
        }
    }

    async fn publish(
        &self,
        file: WorkspaceFile,
        task: Option<&str>,
        remaining: u64,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<(String, String, u64), CaptureFailure> {
        check.verify().await?;
        // The stager refuses a file over the smaller of the per-file limit and
        // the remaining request total before it copies, so no extra file is read.
        let limit = remaining.min(self.asset.max_bytes());
        let (bytes, size, digest) =
            stage_workspace_file(self.asset, self.source, (file.path, limit), self.deadline)
                .await
                .map_err(|failure| total_failure(failure, limit < self.asset.max_bytes()))?;
        let (upload, object) = put(
            self.asset,
            self.session,
            (&self.project, task, &file.name),
            (bytes.into_body(), size, digest),
            check,
        )
        .await?;
        let published =
            complete_upload(self.session, &self.project, &upload, self.deadline, check).await?;
        if published["upload_id"] != upload
            || published["object_id"] != object
            || published["object_version"] != 1
            || published["size"] != size
            || published["sha256"] != json!(digest)
        {
            return Err(refusal("SOURCE_CHANGED"));
        }
        Ok((upload, object, size))
    }
}

/// A file over the remaining request total reports the total, not the per-file limit.
fn total_failure(failure: CaptureFailure, total_bound: bool) -> CaptureFailure {
    match failure {
        CaptureFailure::Refused(code) if total_bound && code == "FILE_TOO_LARGE" => {
            refusal("CAPACITY_EXCEEDED")
        }
        failure => failure,
    }
}

fn parse_id(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|id| identifier_valid(id))
}

fn invalid_round() -> CaptureFailure {
    invalid_field("round_id", "the ID of a draft media round in this project")
}

#[cfg(test)]
mod tests;
