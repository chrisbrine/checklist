pub(crate) mod legacy_mac;
use crate::auth::Session;
use anyhow::{Context, Result, ensure};
use checklist_client_transport::command::{admit, known_outcome};
use checklist_desktop_core::{OwnerCommandInput, OwnerHttpWriteInput, TransportReply};
use checklist_domain::identity::{Digest, Envelope};
use checklist_wire::browser_write::owner_http_write_method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) mod claims;
mod grants;
pub(crate) mod native;
pub(crate) mod receipt;
mod retention;

const JOURNAL: &str = "commands";
#[derive(Serialize, Deserialize, PartialEq, Clone)]
pub struct Intent {
    pub route: String,
    pub project: Option<String>,
    pub args: Value,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    intent: Intent,
    command: Uuid,
    admission: String,
    receipt: Option<TransportReply>,
}

type Records = BTreeMap<Uuid, Pending>;

impl Intent {
    pub(crate) fn method(&self) -> Result<&str> {
        if self.route.starts_with('/') {
            Ok(owner_http_write_method(&self.route)
                .context("unknown route")?
                .0)
        } else {
            Ok(&self.route)
        }
    }

    async fn reserve(self, session: &Session, id: Uuid) -> Result<Pending> {
        ensure!(self.route != native::SAVE, "missing native admission");
        session.claims.check(&self)?;
        retention::check(&session.state, id)?;
        let admission = admit(session.authorized(session.post("/v1/command-admissions"))).await?;
        Ok(Pending {
            intent: self,
            command: admission.command_id,
            admission: admission.proof().to_owned(),
            receipt: None,
        })
    }

    fn normalize(&mut self) -> Result<()> {
        ensure!(
            !self
                .args
                .as_object()
                .is_some_and(|a| a.contains_key("secret_payload")),
            "secret payload requires transient staging"
        );
        ensure!(
            self.args.get("claim_token").is_none(),
            "private credential in page input"
        );
        match self.method()? {
            method if grants::applies(method) => {
                grants::canonical(self)?;
            }
            "integration_credential_stage" | "integration_app_flow_start" | "upload_reissue" => {
                anyhow::bail!("operation must not be journaled")
            }
            "upload_commit" => {
                let upload = self.route.rsplit('/').nth(1).context("missing upload ID")?;
                checklist_client_transport::command::canonical_id(upload)?;
                let normalized = json!({"upload_id":upload});
                ensure!(
                    self.args == json!({}) || self.args == normalized,
                    "wrong upload"
                );
                self.args = normalized;
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn submit(mut self, session: &Session, id: Uuid) -> Result<TransportReply> {
        self.normalize()?;
        let mut records: Records = session.state.load(JOURNAL)?.unwrap_or_default();
        claims::original(&mut self, &records)?;
        if let Some(row) = records.get(&id) {
            ensure!(
                row.intent == self,
                "command ID reused with different arguments"
            );
            if let Some(reply) = &row.receipt {
                return receipt::cached(reply, &self, id);
            }
        } else {
            records.insert(id, self.reserve(session, id).await?);
            retention::save(&session.state, &mut records, id)?;
        }
        let row = records.get_mut(&id).context("missing action")?;
        let reply = row.execute(session, id).await?;
        if reply.status != 202 {
            row.receipt = Some(reply.clone());
            row.admission.clear();
            retention::save(&session.state, &mut records, id)?;
        }
        Ok(reply)
    }
}

impl Pending {
    async fn challenge(&self, session: &Session, args: &Value) -> Result<Envelope> {
        let method = self.intent.method()?;
        let digest = Digest::command_payload(method, self.intent.project.as_deref(), args)?;
        let mut fields = json!({"command_id":self.command,"method":method,"payload_sha256":digest});
        if let Some(project) = &self.intent.project {
            fields["project_id"] = json!(project)
        }
        session.challenge(&fields).await
    }

    async fn execute(&self, session: &Session, id: Uuid) -> Result<TransportReply> {
        if self.intent.route == native::SAVE {
            return self.save_reference(session, id).await;
        }
        if grants::applies(self.intent.method()?) {
            return self.grant(session, id).await;
        }
        let fields = session.claims.authorize(&self.intent)?;
        let args = &fields;
        let e = self.challenge(session, args).await?;
        let project_id = self.intent.project.as_deref();
        let command_id = self.command;
        let admission_proof = Some(self.admission.as_str());
        let envelope = Some(&e);
        let transport = &session.transport;
        let reply = if self.intent.route.starts_with('/') {
            transport
                .execute_http_write(&OwnerHttpWriteInput {
                    path: &crate::runtime::native_path(&self.intent.route)?,
                    project_id,
                    args,
                    command_id,
                    admission_proof,
                    envelope,
                })
                .await?
        } else {
            transport
                .execute_command(&OwnerCommandInput {
                    method: &self.intent.route,
                    project_id,
                    args,
                    command_id,
                    admission_proof,
                    envelope,
                })
                .await?
        };
        let mut reply = self.verify(reply, id)?;
        session.claims.receipt(&self.intent, &mut reply)?;
        Ok(reply)
    }

    fn verify(&self, mut reply: TransportReply, id: Uuid) -> Result<TransportReply> {
        let mut value: Value =
            serde_json::from_str(reply.body.as_deref().context("missing receipt")?)?;
        let outcome = known_outcome(&value, self.command).context("unconfirmed receipt")?;
        let status = match outcome {
            "succeeded" | "committed" => "succeeded",
            "accepted" => "queued",
            _ => "failed",
        };
        ensure!(
            (reply.status < 300) == (status != "failed"),
            "inconsistent receipt status"
        );
        let result = self.result(value["data"].take(), status, id)?;
        let page = if status == "failed" {
            json!({"error":{"code":value["error"]["code"]}})
        } else {
            json!({"command_id":id,"status":status,"proof_kind":"owner_device","result":result})
        };
        // A signed grant stays inside the encrypted journal until Objects::project
        // replaces it with a view-local handle. Only the projection may reach IPC.
        reply.body = Some(page.to_string());
        Ok(reply)
    }
    fn result(&self, mut result: Value, status: &str, id: Uuid) -> Result<Value> {
        if let (Some(actual), Some(expected)) = (
            result["project_id"].as_str(),
            self.intent.project.as_deref(),
        ) {
            ensure!(actual == expected, "wrong receipt scope");
        }
        if status == "succeeded" {
            result = receipt::project(&self.intent, result, id)?;
        }
        if let Some(revision) = result["revision"].as_u64() {
            result["revision"] = json!(revision.to_string())
        }
        if self.intent.method()? == "upload_reserve" && status == "succeeded" {
            ensure!(result.is_object(), "missing reservation");
            result["reservation_command_id"] = json!(self.command);
        }
        Ok(result)
    }
}

pub async fn recover(
    session: &Session,
    scope: &checklist_desktop_core::DesktopScope,
    retry: Option<Uuid>,
) -> Result<()> {
    let mut records: Records = session.state.load(JOURNAL)?.unwrap_or_default();
    if let Some(id) = retry {
        let record = records.remove(&id).context("no such action")?;
        ensure!(record.receipt.is_none(), "action already settled");
        ensure!(
            scope.allows_project(record.intent.project.as_deref()),
            "project no longer authorized"
        );
        if record.intent.route == native::SAVE {
            crate::capabilities::check_retry(session, &record.intent).await?;
        }
        let reply = record.intent.submit(session, id).await?;
        ensure!((200..300).contains(&reply.status), "action rejected");
        println!("Action {id} returned HTTP {}", reply.status);
    } else {
        for (id, row) in records {
            if row.receipt.is_none() && scope.allows_project(row.intent.project.as_deref()) {
                println!("{id} {}", row.intent.method()?);
            }
        }
    }
    Ok(())
}
