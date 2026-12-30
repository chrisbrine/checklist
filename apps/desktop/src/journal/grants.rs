// Auth mutations sign the route parameters as well as the normalized request.
// The identity API accepts only the original body, with no route parameters.
use super::{Intent, Pending, native};
use crate::auth::Session;
use anyhow::{Context, Result, ensure};
use checklist_client_transport::command::CommandRequest;
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::capabilities_valid;
use checklist_wire::browser_write::{WriteInput, build_challenge_request, owner_http_write_method};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    capabilities: Vec<String>,
    all_projects: Option<bool>,
}

fn replacement(parts: &[&str], _: &str, input: &WriteInput) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "issuers", issuer, "grants"] = parts else {
        return None;
    };
    let req: Replacement = serde_json::from_value(input.args.clone()).ok()?;
    let count = req.capabilities.len();
    let capabilities = req.capabilities.into_iter().collect::<BTreeSet<_>>();
    if input.project_id.is_some()
        || capabilities.len() != count
        || !capabilities_valid(&capabilities)
    {
        return None;
    }
    let mut args = json!({"issuer_id":issuer, "capabilities":capabilities});
    if let Some(all) = req.all_projects {
        args["all_projects"] = json!(all);
    }
    Some((None, args))
}

pub(super) fn applies(method: &str) -> bool {
    matches!(
        method,
        "POST /v1/auth/issuers/{issuer_id}/grants"
            | "POST /v1/auth/issuers/{id}/revoke"
            | "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke"
    )
}

fn path(intent: &Intent, route_project: Option<&str>) -> Result<String> {
    let Some(raw) = route_project else {
        ensure!(intent.project.is_none(), "unexpected grant scope");
        return Ok(intent.route.clone());
    };
    let scope = intent.project.as_deref().context("missing project")?;
    let decoded = checklist_wire::browser_selector::decode(raw);
    ensure!(decoded.as_deref().unwrap_or(raw) == scope, "wrong project");
    let mut url = reqwest::Url::parse("https://localhost/v1/auth/project-grants/")?;
    url.path_segments_mut()
        .expect("base")
        .pop_if_empty()
        .push(scope);
    let tail = intent.route.rsplit('/').nth(1).context("missing issuer")?;
    Ok(format!("{}/{tail}/revoke", url.path()))
}

pub(super) fn canonical(intent: &Intent) -> Result<(String, Value)> {
    let (method, project) = owner_http_write_method(&intent.route).context("invalid route")?;
    ensure!(applies(method), "unsupported mutation");
    let path = path(intent, project)?;
    let input = WriteInput {
        project_id: intent.project.clone(),
        args: intent.args.clone(),
        command_id: None,
    };
    let (signed, _) = build_challenge_request(
        &path,
        method,
        intent.project.as_deref(),
        &input,
        replacement,
    )
    .context("invalid grant arguments")?;
    let issuer = signed.args["issuer_id"]
        .as_str()
        .context("missing issuer")?;
    ensure!(
        signed.project_id == intent.project && crate::capabilities::valid_id(issuer),
        "invalid grant scope"
    );
    Ok((path, signed.args))
}

impl Pending {
    pub(super) async fn grant(&self, session: &Session, id: Uuid) -> Result<TransportReply> {
        let (path, args) = canonical(&self.intent)?;
        let request = native::signed(
            session,
            &path,
            self.intent.method()?,
            self.intent.project.as_deref(),
            &args,
            self.command,
        )
        .await?;
        let reply = CommandRequest::new(self.intent.args.clone(), false)
            .send(request, self.command, &self.admission)
            .await?;
        self.host_receipt(reply, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grant_body_is_strict_and_only_signature_sorts_capabilities() {
        let intent = |args| Intent {
            route: "/v1/auth/issuers/box/grants".into(),
            project: None,
            args,
        };
        let input = intent(json!({"capabilities":["write","read"]}));
        let (_, mapped) = canonical(&input).unwrap();
        assert_eq!(
            mapped,
            json!({"issuer_id":"box","capabilities":["read","write"]})
        );
        assert_eq!(input.args, json!({"capabilities":["write","read"]}));
        for args in [
            json!({"capabilities":["full","read"]}),
            json!({"capabilities":["read","read"]}),
            json!({"capabilities":["full"],"issuer_id":"other"}),
            json!({"capabilities":["full"],"project_id":"other"}),
        ] {
            assert!(canonical(&intent(args)).is_err());
        }
        let foreign = Intent {
            route: "/v1/auth/project-grants/p1_70/box/revoke".into(),
            project: Some("q".into()),
            args: json!({}),
        };
        assert!(canonical(&foreign).is_err());
    }
}
