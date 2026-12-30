//! Translate shared, scoped download links to native leases. Only the verified
//! content crosses IPC. Neither signed URLs nor lease handles belong on the page.
use super::Objects;
use crate::auth::Session;
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    command::{admit, canonical_id, known_outcome},
    http::{read_success, with_json},
};
use checklist_domain::identity::Digest;
use checklist_wire::{browser_selector, protocol::path_id};
use reqwest::{Request, Url};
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
        Self::consume_attachment(
            lease,
            async |lease| {
                self.fetch_attachment(session, lease, ticket, id, representation)
                    .await
            },
            async |args| self.command(session, "attachment_read_release", args).await,
        )
        .await
    }

    async fn consume_attachment(
        lease: Value,
        fetch: impl AsyncFnOnce(&Value) -> Result<Value>,
        close: impl AsyncFnOnce(Value) -> Result<Value>,
    ) -> Result<Value> {
        let hold = lease["read_hold_id"]
            .as_str()
            .context("missing read hold")?;
        canonical_id(hold)?;
        // The server read hold ends with the transfer. Quick Look separately
        // owns the local file until its own panel is closed or replaced.
        let result = fetch(&lease).await;
        let release = close(json!({"read_hold_id":hold})).await?;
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
    async fn command(&self, session: &Session, method: &str, args: Value) -> Result<Value> {
        ensure!(
            matches!(method, "attachment_read" | "attachment_read_release"),
            "unsupported lease command"
        );
        let admission = admit(session.authorized(session.post("/v1/command-admissions"))).await?;
        let command = admission.command_id;
        let mut reply = crate::journal::native::command(
            session,
            method,
            &self.project,
            args,
            command,
            admission.proof(),
        )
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
        media: &crate::media::MediaHub,
        (round, item, target, reference): (&str, &str, &str, &str),
    ) -> Result<Value> {
        canonical_id(reference)?;
        let args = json!({"project_id":self.project,"round_id":round,"item_id":item,"target_id":target,
            "reference_id":reference,"representation":"lease","seconds":180});
        let request = session.authorized(session.post("/v1/commands/media_original_read"));
        let lease: Value = read_success(with_json(request, &args)?).await?;
        let reply = self
            .consume_media(
                reference,
                lease,
                async |full| Objects::signed(session, full).await,
                async |path, body| {
                    read_success(with_json(session.authorized(session.post(path)), body)?)
                        .await
                        .map_err(Into::into)
                },
            )
            .await?;
        let mime = reply["type"].as_str().unwrap_or("application/octet-stream");
        media.record_verified_original(
            crate::media::dwell::OriginalKey {
                project_id: self.project.clone(),
                round_id: round.to_owned(),
                item_id: item.to_owned(),
                target_id: target.to_owned(),
                reference_id: reference.to_owned(),
                version: self.version,
                sha256: self.digest.clone(),
            },
            mime,
        );
        Ok(reply)
    }

    async fn consume_media(
        &self,
        reference: &str,
        lease: Value,
        fetch: impl AsyncFnOnce(&Value) -> Result<Value>,
        post: impl AsyncFnOnce(&str, &Value) -> Result<Value>,
    ) -> Result<Value> {
        let id = lease["lease_id"]
            .as_str()
            .context("missing media lease ID")?;
        canonical_id(id)?;
        // Keep selection and transfer errors until the acquired reader is closed.
        let result = match self.media_selection(reference, &lease) {
            Ok(full) => fetch(&full).await,
            Err(error) => Err(error),
        };
        let body = json!({"project_id":self.project,"lease_id":id});
        let receipt = post("/v1/commands/media_example_read_release", &body).await?;
        ensure!(
            receipt["lease_id"] == id
                && receipt["closed"] == true
                && matches!(receipt["state"].as_str(), Some("active" | "released")),
            "unconfirmed media lease closure"
        );
        result
    }

    fn media_selection(&self, reference: &str, lease: &Value) -> Result<Value> {
        let file = &lease["attachment"];
        self.check(file)?;
        ensure!(
            lease["reference_id"] == reference
                && file["id"] == reference
                && lease["expires_at"] == lease["transfer"]["expires_at"],
            "wrong media lease"
        );
        Ok(
            json!({"transfer":lease["transfer"],"offset":0,"length":file["size"],
            "size":file["size"],"sha256":self.digest}),
        )
    }
}

pub(super) async fn managed(
    session: &Session,
    request: &Request,
    media: &crate::media::MediaHub,
) -> Result<Value> {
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
                .media(
                    session,
                    media,
                    (&id(round)?, &id(item)?, &id(target)?, reference),
                )
                .await
        }
        _ => anyhow::bail!("unsupported managed download"),
    }
}

#[cfg(test)]
mod tests;
