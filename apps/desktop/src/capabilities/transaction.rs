use super::{
    peer,
    reference::{self, Save},
    selection::Selection,
};
use crate::{
    auth::Session,
    journal::{Intent, native},
};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::command::{Admission, admit};
use checklist_domain::identity::{Digest, Signature};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Target {
    pub project: String,
    pub task: String,
    pub id: Uuid,
    pub local: Uuid,
    pub revision: u64,
    pub save: Option<Save>,
}

impl Target {
    fn unsigned(&self, item: &Selection) -> Value {
        let mut args = json!({"task_id":self.task,"expected_ticket_revision":self.revision,
            "workspace_revision":item.binding["revision"]});
        if let Some(save) = &self.save {
            args["request"] = json!(save.request);
            if let Some(id) = &save.attachment_id {
                args["attachment_id"] = json!(id);
                args["expected_revision"] = json!(save.expected_revision);
            }
        }
        args
    }

    fn wire(&self, session: &Session, item: &Selection, admission: &Admission) -> Result<Value> {
        let mut msg = session.machine_context()?;
        let fields = msg.as_object_mut().context("missing identity")?;
        fields.extend(
            self.unsigned(item)
                .as_object()
                .context("missing target")?
                .clone(),
        );
        for key in [
            "machine_id",
            "machine_generation",
            "machine_grant_generation",
            "root_ref",
            "root_fingerprint",
        ] {
            msg[key] = item.binding[key].clone();
        }
        msg["project_id"] = json!(self.project);
        msg["command_id"] = json!(admission.command_id);
        msg["admission"] = json!(admission.proof());
        msg["kind"] = json!(item.kind);
        msg["local_ref"] = json!(self.local);
        msg["target_path"] = json!(item.path);
        if let Some(id) = msg.as_object_mut().and_then(|m| m.remove("attachment_id")) {
            let revision = msg["expected_revision"].take();
            msg.as_object_mut()
                .context("invalid relink")?
                .remove("expected_revision");
            msg["relink"] = json!({"attachment_id":id,"expected_revision":revision});
        }
        Ok(msg)
    }

    fn check_file(&self, file: &Value, item: &Selection) -> Result<()> {
        ensure!(
            file.as_object().is_some_and(|o| o.len() == 5)
                && file["local_ref"] == self.local.to_string()
                && file["name"] == item.name
                && file["kind"] == item.kind,
            "wrong local file"
        );
        let size = file["size"].as_u64().context("missing size")?;
        ensure!(
            if item.kind == "file" {
                size == item.size
            } else {
                size <= 2 * 1024 * 1024 * 1024
            },
            "wrong size"
        );
        ensure!(
            file["sha256"]
                .as_str()
                .is_some_and(|s| Digest::valid_hex(s, 64)),
            "invalid digest"
        );
        Ok(())
    }

    fn intent(&self, item: &Selection, reply: Value, now: i64) -> Result<Intent> {
        let file = &reply["file"];
        self.check_file(file, item)?;
        let mut args = self.unsigned(item);
        args["file"] = file.clone();
        ensure!(
            reply["status"] == "ok" && reply["unsigned_args"] == args,
            "different reference proof"
        );
        let proof = &reply["machine_proof"];
        check_proof(proof, &item.binding, now)?;
        args["machine_proof"] = proof.clone();
        Ok(Intent {
            route: native::SAVE.into(),
            project: Some(self.project.clone()),
            args,
        })
    }

    fn replay(&self, item: &Selection, prior: &Intent) -> Result<()> {
        ensure!(
            prior.route == native::SAVE && prior.project.as_deref() == Some(&self.project),
            "command scope changed"
        );
        self.check_file(&prior.args["file"], item)?;
        let mut args = self.unsigned(item);
        args["file"] = prior.args["file"].clone();
        args["machine_proof"] = prior.args["machine_proof"].clone();
        ensure!(args == prior.args, "command changed");
        Ok(())
    }

    async fn prepare(&self, session: &Session, item: &Selection) -> Result<Intent> {
        let revision = reference::ticket_revision(session, &self.project, &self.task).await?;
        ensure!(revision == self.revision, "ticket changed");
        let admission = admit(session.authorized(session.post("/v1/command-admissions"))).await?;
        let request =
            zeroize::Zeroizing::new(serde_json::to_vec(&self.wire(session, item, &admission)?)?);
        let response = tokio::task::spawn_blocking(move || peer::prove(&request)).await??;
        let reply = checklist_wire::json_input::decode_unique(&response)?;
        item.recheck()?;
        let intent = self.intent(
            item,
            reply,
            time::OffsetDateTime::now_utc().unix_timestamp(),
        )?;
        native::reserve(&session.state, self.id, &intent, admission)?;
        Ok(intent)
    }

    pub(super) async fn submit(&self, session: &Session, item: &Selection) -> Result<Value> {
        let intent = match native::previous(&session.state, self.id)? {
            Some(prior) => {
                self.replay(item, &prior)?;
                prior
            }
            None => self.prepare(session, item).await?,
        };
        let file = intent.args["file"].clone();
        let reply = intent.submit(session, self.id).await?;
        let receipt: Value =
            serde_json::from_str(reply.body.as_deref().context("missing receipt")?)?;
        ensure!(
            reply.status == 200
                && receipt["command_id"] == self.id.to_string()
                && receipt["status"] == "succeeded",
            "reference refused"
        );
        self.project_result(&receipt["result"], &file, item)
    }

    fn project_result(&self, data: &Value, file: &Value, item: &Selection) -> Result<Value> {
        let id = data["id"]
            .as_str()
            .filter(|id| reference::valid_id(id))
            .context("invalid attachment")?;
        let revision = data["revision"]
            .as_str()
            .context("no revision")?
            .parse::<u64>()?;
        ensure!(
            data["project_id"] == self.project
                && data["task_id"] == self.task
                && data["mode"] == "external_reference",
            "wrong receipt"
        );
        ensure!(
            data["workspace_revision"] == item.binding["revision"]
                && data["machine_id"] == item.binding["machine_id"]
                && data["root_ref"] == item.binding["root_ref"],
            "workspace changed"
        );
        ensure!(
            ["sha256", "size", "kind", "name", "local_ref"]
                .iter()
                .all(|k| data[*k] == file[*k]),
            "changed selection"
        );
        let prior = self
            .save
            .as_ref()
            .and_then(|s| s.attachment_id.as_deref().zip(s.expected_revision));
        ensure!(
            prior.map_or(revision == 1, |(key, n)| key == id && revision == n + 1),
            "wrong attachment version"
        );
        if let Some(save) = &self.save {
            return Ok(
                json!({"project_id":self.project,"task_id":self.task,"request":save.request,
                "id":id,"revision":revision,"kind":item.kind,"name":item.name,"sha256":file["sha256"]}),
            );
        }
        // Saving a reference checks the ticket revision without changing it.
        Ok(
            json!({"command_id":self.id,"result":{"project_id":self.project,"task_id":self.task,"task_revision":self.revision}}),
        )
    }
}

fn check_proof(proof: &Value, binding: &Value, now: i64) -> Result<()> {
    ensure!(
        proof.as_object().is_some_and(|o| o.len() == 5),
        "unexpected proof fields"
    );
    for key in [
        "machine_id",
        "machine_generation",
        "machine_grant_generation",
    ] {
        ensure!(proof[key] == binding[key], "different machine grant");
    }
    let expiry = proof["expires_at"].as_i64().context("missing expiry")?;
    ensure!(expiry > now && expiry <= now + 60, "expired machine proof");
    Signature::parse(proof["signature"].as_str().context("missing signature")?)?;
    Ok(())
}

#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
