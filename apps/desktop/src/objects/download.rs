//! Translate shared, scoped download links to native leases. Only the verified
//! content crosses IPC. Neither signed URLs nor lease handles belong on the page.
use super::Objects;
use crate::auth::Session;
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    command::{CommandRequest, admit, canonical_id, known_outcome},
    http::{read_success, with_json},
};
use checklist_domain::identity::{Digest, encode_secret};
use checklist_wire::{browser_selector, protocol::path_id};
use reqwest::{Request, Url, header::HeaderValue};
use serde_json::{Value, json};

struct Target {
    project: String,
    version: i64,
    digest: String,
}

impl Target {
    fn parse(url: &Url, selector: &str) -> Result<Self> {
        let project = browser_selector::decode(selector).context("invalid project")?;
        let query = url.query().context("missing selector")?;
        let (v, tail) = query
            .strip_prefix("object_version=")
            .and_then(|s| s.split_once("&sha256="))
            .context("missing object version")?;
        let version = v.parse::<i64>()?;
        ensure!(version > 0 && version.to_string() == v, "invalid version");
        let digest = tail
            .strip_suffix("&download=1")
            .context("download required")?;
        ensure!(Digest::valid_hex(digest, 64), "invalid digest");
        Ok(Self {
            project,
            version,
            digest: digest.into(),
        })
    }

    fn check(&self, file: &Value) -> Result<()> {
        ensure!(
            file["object_version"] == self.version && file["sha256"] == self.digest,
            "object version or digest changed"
        );
        ensure!(
            file["size"]
                .as_u64()
                .is_some_and(|v| v <= checklist_client_transport::FRAME_BYTES as u64),
            "invalid download size"
        );
        Ok(())
    }

    async fn attachment(
        &self,
        session: &Session,
        ticket: &str,
        id: &str,
        representation: &str,
    ) -> Result<Value> {
        let args = json!({"attachment_id":id,"representation":representation,"object_version":self.version});
        let lease = self.command(session, "attachment_read", args).await?;
        let hold = lease["read_hold_id"]
            .as_str()
            .context("missing read hold")?;
        canonical_id(hold)?;
        let result = self
            .fetch_attachment(session, &lease, ticket, id, representation)
            .await;
        // Close even when selection, integrity or network checks fail.
        let release = self
            .command(
                session,
                "attachment_read_release",
                json!({"read_hold_id":hold}),
            )
            .await?;
        ensure!(release["read_hold_id"] == hold, "incorrect hold receipt");
        result
    }

    async fn fetch_attachment(
        &self,
        session: &Session,
        lease: &Value,
        ticket: &str,
        id: &str,
        representation: &str,
    ) -> Result<Value> {
        self.check(lease)?;
        ensure!(
            lease["project_id"] == self.project
                && lease["task_id"] == ticket
                && lease["id"] == id
                && lease["representation"] == representation
                && lease["mode"] == "managed"
                && lease["unlinked"] == false,
            "wrong attachment"
        );
        ensure!(
            lease["eof"] == true && lease["offset"] == 0 && lease["length"] == lease["size"],
            "incomplete attachment"
        );
        Objects::signed(session, lease).await
    }

    // Attachment reads require host-only commands. Keep the general browser
    // command allowlist closed and bind each signature to a fresh admission.
    async fn command(&self, session: &Session, method: &str, mut args: Value) -> Result<Value> {
        ensure!(
            matches!(method, "attachment_read" | "attachment_read_release"),
            "unsupported lease command"
        );
        let admission = admit(session.authorized(session.post("/v1/command-admissions"))).await?;
        let command = admission.command_id;
        let project = self.project.as_str();
        let digest = Digest::command_payload(method, Some(project), &args)?;
        let fields = json!({"command_id":command,"method":method,"project_id":project,"payload_sha256":digest});
        let proof = session.challenge(&fields).await?;
        ensure!(
            proof.purpose == "owner_command"
                && proof.method == method
                && proof.command_id == command
                && proof.project_id.as_deref() == Some(project)
                && proof.payload_sha256 == digest,
            "wrong lease challenge"
        );
        let signature = session.transport.key_store().sign_envelope(&proof)?;
        let mut header = HeaderValue::from_str(&encode_secret(signature.as_bytes()))?;
        header.set_sensitive(true);
        let request = session
            .authorized(session.post(&format!("/v1/commands/{method}")))
            .header("checklist-device-id", proof.issuer_id)
            .header("checklist-challenge-id", proof.challenge_id.to_string())
            .header("checklist-signature", header);
        args["project_id"] = json!(project);
        let mut reply = CommandRequest::new(args, false)
            .send(request, command, admission.proof())
            .await?;
        ensure!(
            matches!(
                known_outcome(&reply, command),
                Some("succeeded" | "committed")
            ),
            "lease refused"
        );
        Ok(reply["data"].take())
    }

    async fn media(
        &self,
        session: &Session,
        round: &str,
        item: &str,
        target: &str,
        reference: &str,
    ) -> Result<Value> {
        canonical_id(reference)?;
        let args = json!({"project_id":self.project,"round_id":round,"item_id":item,"target_id":target,
            "reference_id":reference,"representation":"lease","seconds":180});
        let request = session.authorized(session.post("/v1/commands/media_original_read"));
        let lease: Value = read_success(with_json(request, &args)?).await?;
        let file = &lease["attachment"];
        self.check(file)?;
        ensure!(
            lease["reference_id"] == reference
                && file["id"] == reference
                && lease["expires_at"] == lease["transfer"]["expires_at"],
            "wrong media lease"
        );
        let full = json!({"transfer":lease["transfer"],"offset":0,"length":file["size"],
            "size":file["size"],"sha256":self.digest});
        Objects::signed(session, &full).await
    }
}

pub(super) async fn managed(session: &Session, request: &Request) -> Result<Value> {
    ensure!(!request.headers().contains_key("range"), "whole files only");
    let url = request.url();
    let path = url
        .path()
        .strip_prefix("/v1/web/projects/")
        .context("wrong prefix")?;
    let (selector, suffix) = path.split_once('/').context("missing project")?;
    let object = Target::parse(url, selector)?;
    let id = |s| path_id(s).context("invalid identifier");
    let parts = suffix.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        [
            "tickets",
            ticket,
            "attachments",
            attachment,
            representation @ ("original" | "preview"),
        ] => {
            object
                .attachment(session, &id(ticket)?, &id(attachment)?, representation)
                .await
        }
        ["media", round, item, target, reference] => {
            object
                .media(session, &id(round)?, &id(item)?, &id(target)?, reference)
                .await
        }
        _ => anyhow::bail!("unsupported managed download"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_selection_rejects_query_ambiguity_and_changed_content() {
        let hash = "a".repeat(64);
        let query = format!("object_version=2&sha256={hash}&download=1");
        let parse = |q: &str| {
            Target::parse(
                &Url::parse(&format!("https://example.org/?{q}")).unwrap(),
                "p1_78",
            )
        };
        for invalid in [
            query.replace("=2", "=0"),
            query.replace("=2", "=02"),
            query.replace("&download=1", ""),
            format!("{query}&download=1"),
            query.replace(&hash, "bad"),
        ] {
            assert!(parse(&invalid).is_err());
        }
        let target = parse(&query).unwrap();
        assert_eq!(target.project, "x");
        let mut file = json!({"object_version":2,"sha256":hash,"size":4});
        target.check(&file).unwrap();
        file["object_version"] = json!(1);
        assert!(target.check(&file).is_err());
        file["object_version"] = json!(2);
        file["sha256"] = json!("b".repeat(64));
        assert!(target.check(&file).is_err());
    }
}
