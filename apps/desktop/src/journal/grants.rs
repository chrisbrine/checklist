// Auth mutations sign route parameters and normalized payloads, while the
// identity API accepts only the strict caller body with no route parameters.
use super::{Intent, Pending, native};
use crate::{auth::Session, capabilities::valid_id};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::command::CommandRequest;
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::{
    Digest, EnrollmentPurpose, EnrollmentTarget, MachineApproval, MachineHost, capabilities_valid,
};
use checklist_wire::browser_write::{
    WriteInput, build_challenge_request, canonical_command_id, owner_http_write_method,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

const OWNER_ENROLL: &str = "POST /v1/auth/owner/enrollments";
const MACHINE_ENROLL: &str = "POST /v1/auth/machines/enrollments";
const ISSUER_REVOKE: &str = "POST /v1/auth/issuers/{id}/revoke";
const KEY_APPROVAL: &str = "POST /v1/auth/issuers/{id}/key-approvals";
const ISSUER_HOST: &str = "POST /v1/auth/issuers/{issuer_id}/host";
const ISSUER_GRANTS: &str = "POST /v1/auth/issuers/{issuer_id}/grants";
const COMPUTER_RENAME: &str = "POST /v1/auth/computers/{computer_id}/rename";
const WORKSPACE_REVOKE: &str = "POST /v1/auth/container-workspaces/{id}/revoke";
const GRANT_REVOKE: &str = "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentInput {
    purpose: EnrollmentPurpose,
    target: EnrollmentTarget,
    machine: Option<MachineApproval>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssociationInput {
    host: MachineHost,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameInput {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    capabilities: Vec<String>,
    all_projects: Option<bool>,
}

pub(super) fn applies(method: &str) -> bool {
    matches!(
        method,
        OWNER_ENROLL
            | MACHINE_ENROLL
            | ISSUER_REVOKE
            | KEY_APPROVAL
            | ISSUER_HOST
            | ISSUER_GRANTS
            | COMPUTER_RENAME
            | WORKSPACE_REVOKE
            | GRANT_REVOKE
    )
}

fn auth_domain(
    parts: &[&str],
    method: &str,
    input: &WriteInput,
) -> Option<(Option<String>, Value)> {
    if input.project_id.is_some() {
        return None;
    }
    match method {
        OWNER_ENROLL | MACHINE_ENROLL | KEY_APPROVAL => enrollment(parts, method, &input.args),
        ISSUER_HOST => host_association(parts, &input.args),
        COMPUTER_RENAME => host_rename(parts, &input.args),
        ISSUER_GRANTS => replacement(parts, &input.args),
        _ => None,
    }
}

fn enrollment_valid(parts: &[&str], method: &str, req: &EnrollmentInput) -> bool {
    let issuer = req.target.issuer_id.as_str();
    match method {
        OWNER_ENROLL => req.purpose == EnrollmentPurpose::AdditionalOwner && req.machine.is_none(),
        MACHINE_ENROLL => {
            req.purpose == EnrollmentPurpose::MachineEnroll
                && issuer != "unknown"
                && req.machine.as_ref().is_some_and(|m| m.validate().is_ok())
        }
        KEY_APPROVAL => key_approval_valid(parts, req),
        _ => false,
    }
}

fn key_approval_valid(parts: &[&str], req: &EnrollmentInput) -> bool {
    matches!(parts, ["", "v1", "auth", "issuers", id, "key-approvals"] if *id == req.target.issuer_id)
        && matches!(
            req.purpose,
            EnrollmentPurpose::MachineKeyRotation | EnrollmentPurpose::OwnerKeyRotation
        )
        && req.machine.is_none()
}

fn enrollment(parts: &[&str], method: &str, args: &Value) -> Option<(Option<String>, Value)> {
    let req: EnrollmentInput = serde_json::from_value(args.clone()).ok()?;
    if !enrollment_valid(parts, method, &req)
        || !valid_id(&req.target.issuer_id)
        || req.target.validate(req.purpose).is_err()
    {
        return None;
    }
    Some((
        None,
        json!({"purpose": req.purpose, "target": req.target, "machine": req.machine}),
    ))
}

fn host_association(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "issuers", issuer, "host"] = parts else {
        return None;
    };
    let req: AssociationInput = serde_json::from_value(args.clone()).ok()?;
    if !valid_id(issuer) || req.host.validate().is_err() {
        return None;
    }
    Some((None, json!({"issuer_id": issuer, "host": req.host})))
}

fn host_rename(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "computers", raw_id, "rename"] = parts else {
        return None;
    };
    let computer_id = Uuid::parse_str(raw_id).ok().filter(|id| !id.is_nil())?;
    let req: RenameInput = serde_json::from_value(args.clone()).ok()?;
    MachineHost::validate_name(&req.name).ok()?;
    Some((None, json!({"computer_id": computer_id, "name": req.name})))
}

fn replacement(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "issuers", issuer, "grants"] = parts else {
        return None;
    };
    let req: Replacement = serde_json::from_value(args.clone()).ok()?;
    let count = req.capabilities.len();
    let capabilities = req.capabilities.into_iter().collect::<BTreeSet<_>>();
    if !valid_id(issuer) || capabilities.len() != count || !capabilities_valid(&capabilities) {
        return None;
    }
    let mut out = json!({"issuer_id": issuer, "capabilities": capabilities});
    if let Some(all) = req.all_projects {
        out["all_projects"] = json!(all);
    }
    Some((None, out))
}

fn path(intent: &Intent, method: &str, route_project: Option<&str>) -> Result<String> {
    let Some(raw) = route_project else {
        if method != WORKSPACE_REVOKE {
            ensure!(intent.project.is_none(), "unexpected grant scope");
        }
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

fn valid_root_ref(root: &str) -> bool {
    root.strip_prefix("container-folder:")
        .map_or_else(|| valid_id(root), |tag| Digest::valid_hex(tag, 64))
}

fn require_global(intent: &Intent, signed: &WriteInput) -> Result<()> {
    ensure!(
        signed.project_id.is_none() && intent.project.is_none(),
        "unexpected auth project scope"
    );
    Ok(())
}

fn require_id(value: &Value, label: &str) -> Result<()> {
    let id = value.as_str().with_context(|| format!("missing {label}"))?;
    ensure!(valid_id(id), "invalid {label}");
    Ok(())
}

fn validate_grant_revoke(intent: &Intent, signed: &WriteInput) -> Result<()> {
    let project = signed.args["project_id"]
        .as_str()
        .context("missing project")?;
    ensure!(
        signed.project_id.as_deref() == Some(project) && intent.project.as_deref() == Some(project),
        "invalid grant scope"
    );
    require_id(&signed.args["issuer_id"], "issuer")
}

fn validate_workspace(intent: &Intent, signed: &WriteInput) -> Result<()> {
    let project = signed.project_id.as_deref().context("missing project")?;
    let root = signed.args["root_ref"].as_str().context("missing root")?;
    ensure!(
        canonical_command_id(project) && signed.args["project_id"] == project,
        "invalid workspace project"
    );
    ensure!(
        intent.project.as_deref().is_none_or(|p| p == project) && valid_root_ref(root),
        "invalid workspace target"
    );
    Ok(())
}

fn validate_signed(method: &str, intent: &Intent, signed: &WriteInput) -> Result<()> {
    match method {
        ISSUER_GRANTS | ISSUER_REVOKE | ISSUER_HOST => {
            require_global(intent, signed)?;
            require_id(&signed.args["issuer_id"], "issuer")
        }
        GRANT_REVOKE => validate_grant_revoke(intent, signed),
        COMPUTER_RENAME => {
            require_global(intent, signed)?;
            let raw = signed.args["computer_id"]
                .as_str()
                .context("missing computer")?;
            ensure!(canonical_command_id(raw), "invalid computer target");
            Ok(())
        }
        WORKSPACE_REVOKE => validate_workspace(intent, signed),
        OWNER_ENROLL | MACHINE_ENROLL | KEY_APPROVAL => {
            require_global(intent, signed)?;
            require_id(&signed.args["target"]["issuer_id"], "enrollment target")
        }
        _ => anyhow::bail!("unsupported mutation"),
    }
}

pub(super) fn canonical(intent: &Intent) -> Result<(String, Option<String>, Value)> {
    let (method, route_project) =
        owner_http_write_method(&intent.route).context("invalid route")?;
    ensure!(applies(method), "unsupported mutation");
    let path = path(intent, method, route_project)?;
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
        auth_domain,
    )
    .context("invalid auth arguments")?;
    validate_signed(method, intent, &signed)?;
    Ok((path, signed.project_id, signed.args))
}

impl Pending {
    pub(super) async fn grant(&self, session: &Session, id: Uuid) -> Result<TransportReply> {
        let (path, project, args) = canonical(&self.intent)?;
        let request = native::signed(
            session,
            &path,
            self.intent.method()?,
            project.as_deref(),
            &args,
            self.command,
        )
        .await?;
        let reply = CommandRequest::new(self.intent.args.clone(), false)
            .send(request, self.command, &self.admission)
            .await?;
        if let (Some(actual), Some(expected)) =
            (reply["data"]["project_id"].as_str(), project.as_deref())
        {
            ensure!(actual == expected, "wrong receipt scope");
        }
        self.host_receipt(reply, id)
    }
}

#[cfg(test)]
#[path = "grants_tests.rs"]
mod tests;
