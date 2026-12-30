// Native commands deliberately excluded from the shared page's method list.
use super::{Intent, JOURNAL, Pending, Records, retention};
use crate::{auth::Session, state::State};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::command::{Admission, CommandRequest, known_outcome};
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::{Digest, encode_secret};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const SAVE: &str = "attachment_reference_save";

pub(crate) async fn command(
    session: &Session,
    method: &str,
    project: &str,
    mut args: Value,
    id: Uuid,
    admission: &str,
) -> Result<Value> {
    ensure!(
        matches!(method, "attachment_read" | "attachment_read_release" | SAVE),
        "unsupported host command"
    );
    let path = format!("/v1/commands/{method}");
    let request = signed(session, &path, method, Some(project), &args, id).await?;
    args["project_id"] = json!(project);
    let value = CommandRequest::new(args, false)
        .send(request, id, admission)
        .await?;
    ensure!(
        known_outcome(&value, id).is_some(),
        "unconfirmed native command"
    );
    Ok(value)
}

pub(super) async fn signed(
    session: &Session,
    path: &str,
    method: &str,
    project: Option<&str>,
    args: &Value,
    id: Uuid,
) -> Result<reqwest::RequestBuilder> {
    let digest = Digest::command_payload(method, project, args)?;
    let mut fields = json!({"command_id":id,"method":method,"payload_sha256":digest});
    if let Some(project) = project {
        fields["project_id"] = json!(project);
    }
    let proof = session.challenge(&fields).await?;
    ensure!(
        proof.purpose == "owner_command"
            && proof.method == method
            && proof.command_id == id
            && proof.project_id.as_deref() == project
            && proof.payload_sha256 == digest,
        "wrong host challenge"
    );
    let signature = session.transport.key_store().sign_envelope(&proof)?;
    let mut header = HeaderValue::from_str(&encode_secret(signature.as_bytes()))?;
    header.set_sensitive(true);
    Ok(session
        .authorized(session.post(path))
        .header("checklist-device-id", proof.issuer_id)
        .header("checklist-challenge-id", proof.challenge_id.to_string())
        .header("checklist-signature", header))
}

pub(crate) fn previous(state: &State, id: Uuid) -> Result<Option<Intent>> {
    let mut records: Records = state.load(JOURNAL)?.unwrap_or_default();
    retention::check(state, id)?;
    Ok(records.remove(&id).map(|r| r.intent))
}

pub(crate) fn pending_request(
    state: &State,
    project: &str,
    task: &str,
    request: &Value,
) -> Result<Option<(Uuid, Value)>> {
    let records: Records = state.load(JOURNAL)?.unwrap_or_default();
    Ok(records.into_iter().find_map(|(id, row)| {
        let intent = row.intent;
        (row.receipt.is_none()
            && intent.route == SAVE
            && intent.project.as_deref() == Some(project)
            && intent.args["task_id"] == task
            && intent.args["request"] == *request)
            .then_some((id, intent.args))
    }))
}

pub(crate) fn reserve(
    state: &State,
    id: Uuid,
    intent: &Intent,
    admission: Admission,
) -> Result<()> {
    let mut records: Records = state.load(JOURNAL)?.unwrap_or_default();
    retention::check(state, id)?;
    ensure!(
        intent.route == SAVE && !records.contains_key(&id),
        "conflicting command"
    );
    records.insert(
        id,
        Pending {
            intent: intent.clone(),
            command: admission.command_id,
            admission: admission.proof().to_owned(),
            receipt: None,
        },
    );
    retention::save(state, &mut records, id)
}

impl Pending {
    pub(super) async fn save_reference(
        &self,
        session: &Session,
        id: Uuid,
    ) -> Result<TransportReply> {
        let project = self.intent.project.as_deref().context("missing project")?;
        let value = command(
            session,
            SAVE,
            project,
            self.intent.args.clone(),
            self.command,
            &self.admission,
        )
        .await?;
        self.host_receipt(value, id)
    }
    pub(super) fn host_receipt(&self, value: Value, id: Uuid) -> Result<TransportReply> {
        let status = match known_outcome(&value, self.command) {
            Some("committed" | "succeeded") => 200,
            Some("failed" | "rejected") => 409,
            Some("accepted") if self.intent.route != SAVE => 202,
            _ => anyhow::bail!("unknown host receipt"),
        };
        self.verify(
            TransportReply {
                status,
                content_type: "application/json".into(),
                etag: None,
                body: Some(value.to_string()),
            },
            id,
        )
    }
}
