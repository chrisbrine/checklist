//! Native Finder/file-picker media intake (`L349`). Files are inspected, hashed,
//! reserved, uploaded, and committed strictly inside the host so local paths
//! never cross IPC.
use super::intake_files::{InspectedFile, MAX_FILES, inspect_files, read_verified_bytes};
use crate::{auth::Session, capabilities::valid_id, journal::Intent, platform::owner};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    command::canonical_id,
    http::send,
    object::{signed_url, upload},
};
use checklist_desktop_core::{DesktopScope, TransportReply};
use checklist_domain::identity::Digest;
use checklist_wire::{browser_selector, json_input::decode_unique};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeRequest {
    pub project_id: String,
    pub round_id: String,
    pub task_id: String,
}

impl IntakeRequest {
    pub fn parse(raw: &str, scope: &DesktopScope) -> Result<Self> {
        let req: Self = decode_unique(raw.as_bytes())?;
        ensure!(
            valid_id(&req.project_id) && scope.allows_project(Some(&req.project_id)),
            "unauthorized media intake project"
        );
        ensure!(valid_id(&req.round_id), "invalid media round identifier");
        ensure!(
            req.task_id.is_empty() || valid_id(&req.task_id),
            "invalid linked ticket identifier"
        );
        Ok(req)
    }
}

pub struct IntakeJob {
    pub project_id: String,
    pub round_id: String,
    pub task_id: String,
    paths: Vec<PathBuf>,
}

pub fn prepare(
    raw: &str,
    scope: &DesktopScope,
    picker_available: bool,
) -> Result<crate::capabilities::Request> {
    ensure!(picker_available, "native file picker unavailable");
    let req = IntakeRequest::parse(raw, scope)?;
    let picked = owner::pick_media_files();
    prepare_paths(req, picked)
}

pub(crate) fn prepare_paths(
    req: IntakeRequest,
    picked: Option<Vec<PathBuf>>,
) -> Result<crate::capabilities::Request> {
    let Some(paths) = picked.filter(|list| !list.is_empty()) else {
        return Ok(crate::capabilities::Request::Response(
            json!({"cancelled": true, "files": []}),
        ));
    };
    ensure!(paths.len() <= MAX_FILES, "too many selected media files");
    Ok(crate::capabilities::Request::Work(Box::new(
        crate::capabilities::Work::MediaIntake(IntakeJob {
            project_id: req.project_id,
            round_id: req.round_id,
            task_id: req.task_id,
            paths,
        }),
    )))
}

impl IntakeJob {
    #[cfg(test)]
    pub(crate) fn for_test(
        project_id: &str,
        round_id: &str,
        task_id: &str,
        paths: Vec<PathBuf>,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            round_id: round_id.into(),
            task_id: task_id.into(),
            paths,
        }
    }

    pub async fn run(self, session: &Session) -> Result<Value> {
        verify_round_scope(session, &self.project_id, &self.round_id, &self.task_id).await?;
        let paths = self.paths;
        let files = tokio::task::spawn_blocking(move || inspect_files(&paths)).await??;
        publish_files(session, &self.project_id, &self.task_id, files).await
    }
}

async fn verify_round_scope(
    session: &Session,
    project_id: &str,
    round_id: &str,
    task_id: &str,
) -> Result<()> {
    let mut url = reqwest::Url::parse("https://localhost/v1/queries/media_round_header")?;
    url.query_pairs_mut()
        .append_pair("project_id", project_id)
        .append_pair("round_id", round_id);
    let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    let reply = session.transport.read(&path, None).await?;
    ensure!(reply.status == 200, "media round unavailable");
    let body: Value = serde_json::from_str(reply.body.as_deref().context("empty round reply")?)?;
    let round = &body["data"];
    ensure!(
        round["project_id"] == project_id
            && round["id"] == round_id
            && matches!(round["state"].as_str(), Some("draft" | "open")),
        "round scope mismatch"
    );
    let linked = round["task"]["id"].as_str().unwrap_or("");
    ensure!(linked == task_id, "round ticket mismatch");
    Ok(())
}

async fn publish_files(
    session: &Session,
    project_id: &str,
    task_id: &str,
    files: Vec<InspectedFile>,
) -> Result<Value> {
    let selector = browser_selector::encode(project_id).context("invalid project selector")?;
    let mut published = Vec::with_capacity(files.len());
    for entry in files {
        let object_id = publish_one(session, project_id, &selector, task_id, &entry).await?;
        published.push(json!({
            "object_id": object_id,
            "name": entry.name,
            "sha256": entry.sha256,
            "size": entry.size.to_string(),
        }));
    }
    let out = json!({"files": published});
    crate::runtime::check_public(&out)?;
    Ok(out)
}

async fn publish_one(
    session: &Session,
    project_id: &str,
    selector: &str,
    task_id: &str,
    entry: &InspectedFile,
) -> Result<String> {
    let clone = entry.clone();
    let bytes = tokio::task::spawn_blocking(move || read_verified_bytes(&clone)).await??;
    let digest = Digest::hash(&bytes);
    let reserved = reserve_upload(session, project_id, selector, task_id, entry).await?;
    let (upload_id, object_id, object_version) = verify_reservation(&reserved, entry)?;
    let transfer = &reserved["transfer"];
    let url = signed_url(&transfer["url"], |_| false).context("invalid transfer URL")?;
    ensure!(
        session.transport.config().allows_transfer_origin(&url),
        "unknown transfer origin"
    );
    let put = upload(
        &session.clients.object,
        transfer,
        entry.size,
        digest,
        |_| false,
    )?;
    let put_reply = send(put.body(bytes).timeout(Duration::from_secs(60))).await?;
    ensure!(
        put_reply.status().is_success(),
        "media upload transfer failed"
    );
    commit_upload(
        session,
        project_id,
        selector,
        (&upload_id, &object_id, object_version),
        entry,
    )
    .await?;
    Ok(object_id)
}

async fn reserve_upload(
    session: &Session,
    project_id: &str,
    selector: &str,
    task_id: &str,
    entry: &InspectedFile,
) -> Result<Value> {
    let mut args = json!({
        "kind": "media",
        "name": entry.name,
        "size": entry.size,
        "sha256": entry.sha256,
    });
    if !task_id.is_empty() {
        args["task_id"] = json!(task_id);
    }
    let reply = Intent {
        route: format!("/v1/projects/{selector}/uploads"),
        project: Some(project_id.to_owned()),
        args,
    }
    .submit(session, Uuid::new_v4())
    .await?;
    parse_succeeded(&reply)
}

fn parse_succeeded(reply: &TransportReply) -> Result<Value> {
    ensure!(reply.status == 200, "upload command refused");
    let body: Value = serde_json::from_str(reply.body.as_deref().context("missing receipt")?)?;
    ensure!(body["status"] == "succeeded", "upload command unconfirmed");
    Ok(body["result"].clone())
}

fn canonical_uuid(raw: Option<&str>) -> Result<String> {
    let text = raw.context("missing UUID")?;
    let parsed = canonical_id(text)?;
    ensure!(
        !parsed.is_nil() && parsed.to_string() == text,
        "non-canonical UUID"
    );
    Ok(text.to_owned())
}

fn verify_reservation(reserved: &Value, entry: &InspectedFile) -> Result<(String, String, i64)> {
    let upload_id = canonical_uuid(reserved["upload_id"].as_str())?;
    let object_id = canonical_uuid(reserved["object_id"].as_str())?;
    let version = reserved["object_version"]
        .as_i64()
        .filter(|v| *v > 0)
        .context("invalid object version")?;
    ensure!(
        reserved["sha256"] == entry.sha256
            && reserved["size"].as_u64() == Some(entry.size)
            && reserved["transfer"].is_object(),
        "upload reservation mismatch"
    );
    Ok((upload_id, object_id, version))
}

async fn commit_upload(
    session: &Session,
    project_id: &str,
    selector: &str,
    (upload_id, object_id, object_version): (&str, &str, i64),
    entry: &InspectedFile,
) -> Result<()> {
    let reply = Intent {
        route: format!("/v1/projects/{selector}/uploads/{upload_id}/commit"),
        project: Some(project_id.to_owned()),
        args: json!({"upload_id": upload_id}),
    }
    .submit(session, Uuid::new_v4())
    .await?;
    let saved = parse_succeeded(&reply)?;
    let saved_object = canonical_uuid(saved["object_id"].as_str())?;
    ensure!(
        saved["state"] == "published"
            && saved_object == object_id
            && saved["sha256"] == entry.sha256
            && saved["object_version"].as_i64() == Some(object_version)
            && saved
                .get("size")
                .is_none_or(|v| v.as_u64() == Some(entry.size)),
        "upload commit verification failed"
    );
    Ok(())
}
