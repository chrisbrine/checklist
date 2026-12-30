//! Operations whose API contract excludes durable command receipts.
use crate::{auth::Session, journal::Intent, runtime};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    command::canonical_id,
    http::{read_success, with_json},
};
use checklist_desktop_core::{OwnerHttpWriteInput, TransportReply};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroize;

struct Staging(Intent);

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(Value::String(secret)) = self.0.args.get_mut("secret_payload") {
            secret.zeroize();
        }
    }
}

pub async fn stage(session: &Session, intent: Intent, id: Uuid) -> Result<TransportReply> {
    let request = Staging(intent);
    let intent = &request.0;
    ensure!(
        intent.project.is_none() && intent.route.starts_with('/'),
        "invalid staging scope"
    );
    let method = intent.method()?;
    let digest = Digest::command_payload(method, None, &intent.args)?;
    let fields = json!({"command_id":id,"method":method,"payload_sha256":digest});
    let proof = session.challenge(&fields).await?;
    let mut reply = session
        .transport
        .execute_http_write(&OwnerHttpWriteInput {
            path: &intent.route,
            project_id: None,
            args: &intent.args,
            command_id: id,
            admission_proof: None,
            envelope: Some(&proof),
        })
        .await?;
    ensure!(reply.status == 200, "credential operation rejected");
    let mut value: Value =
        serde_json::from_str(reply.body.as_deref().context("missing response")?)?;
    let data = value["data"].take();
    ensure!(data.is_object(), "invalid staging response");
    runtime::check_public(&data)?;
    reply.body = Some(
        json!({"command_id":id, "status":"succeeded",
        "proof_kind":"owner_device","result":data})
        .to_string(),
    );
    Ok(reply)
}

// Reissue is an authenticated lookup, not a new owner command. The API accepts
// exactly the three original reservation selectors, with no project in the body.
pub async fn reissue(session: &Session, intent: &Intent) -> Result<TransportReply> {
    let project = intent.project.as_deref().context("missing project")?;
    let selector = checklist_wire::browser_selector::encode(project).context("invalid project")?;
    let upload = intent.route.rsplit('/').nth(1).context("missing upload")?;
    canonical_id(upload)?;
    ensure!(
        intent.route == format!("/v1/projects/{selector}/uploads/{upload}/reissue"),
        "invalid scope"
    );
    let args = &intent.args;
    validate_selector(args)?;
    let path = runtime::native_path(&intent.route)?;
    let req = with_json(session.authorized(session.post(&path)), args)?;
    let data: Value = read_success(req).await?;
    ensure!(
        data["upload_id"] == upload
            && data["object_version"] == args["object_version"]
            && data["sha256"] == args["sha256"]
            && data["transfer"].is_object(),
        "reservation changed"
    );
    Ok(TransportReply {
        status: 200,
        content_type: "application/json".into(),
        etag: None,
        body: Some(json!({"data":data}).to_string()),
    })
}

fn validate_selector(args: &Value) -> Result<()> {
    canonical_id(
        args["reservation_command_id"]
            .as_str()
            .context("missing reservation")?,
    )?;
    ensure!(
        args.as_object().is_some_and(|a| a.len() == 3)
            && args["object_version"].as_i64().is_some_and(|v| v > 0)
            && args["sha256"]
                .as_str()
                .is_some_and(|v| Digest::valid_hex(v, 64)),
        "invalid selector"
    );
    Ok(())
}
