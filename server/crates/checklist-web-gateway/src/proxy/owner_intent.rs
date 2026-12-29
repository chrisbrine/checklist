//! Typed identity-domain challenge intent adapter for the browser gateway (CL-1034).

use axum::http::StatusCode;
use checklist_domain::{
    browser_write::{WriteInput, build_challenge_request},
    identity::{EnrollmentPurpose, EnrollmentTarget, MachineApproval, MachineHost, capabilities_valid},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentInput { purpose: EnrollmentPurpose, target: EnrollmentTarget, machine: Option<MachineApproval> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssociationInput { host: MachineHost }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameInput { name: String }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantsInput { capabilities: Vec<String>, all_projects: Option<bool> }

pub(super) fn challenge_request(
    path: &str, method: &str, path_project: Option<&str>, input: &WriteInput,
) -> Result<(WriteInput, String), StatusCode> {
    build_challenge_request(path, method, path_project, input, auth_domain_intent)
        .ok_or(StatusCode::BAD_REQUEST)
}

fn auth_domain_intent(parts: &[&str], method: &str, input: &WriteInput) -> Option<(Option<String>, Value)> {
    if input.project_id.is_some() { return None; }
    match method {
        "POST /v1/auth/owner/enrollments"
        | "POST /v1/auth/machines/enrollments"
        | "POST /v1/auth/issuers/{id}/key-approvals" => enrollment_intent(parts, method, &input.args),
        "POST /v1/auth/issuers/{issuer_id}/host" => associate_host_intent(parts, &input.args),
        "POST /v1/auth/computers/{computer_id}/rename" => rename_host_intent(parts, &input.args),
        "POST /v1/auth/issuers/{issuer_id}/grants" => replace_grants_intent(parts, &input.args),
        _ => None,
    }
}

fn enrollment_intent(parts: &[&str], method: &str, args: &Value) -> Option<(Option<String>, Value)> {
    let req: EnrollmentInput = serde_json::from_value(args.clone()).ok()?;
    let valid = match method {
        "POST /v1/auth/owner/enrollments" => req.purpose == EnrollmentPurpose::AdditionalOwner,
        "POST /v1/auth/machines/enrollments" => req.purpose == EnrollmentPurpose::MachineEnroll,
        "POST /v1/auth/issuers/{id}/key-approvals" => {
            matches!(parts, ["", "v1", "auth", "issuers", id, "key-approvals"] if *id == req.target.issuer_id)
                && matches!(req.purpose, EnrollmentPurpose::MachineKeyRotation | EnrollmentPurpose::OwnerKeyRotation)
        }
        _ => false,
    };
    valid.then(|| (None, json!({"purpose": req.purpose, "target": req.target, "machine": req.machine})))
}

fn associate_host_intent(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "issuers", id, "host"] = parts else { return None; };
    let req: AssociationInput = serde_json::from_value(args.clone()).ok()?;
    req.host.validate().ok()?;
    Some((None, json!({"issuer_id": id, "host": req.host})))
}

fn rename_host_intent(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "computers", raw_id, "rename"] = parts else { return None; };
    let id = Uuid::parse_str(raw_id).ok().filter(|u| !u.is_nil())?;
    let req: RenameInput = serde_json::from_value(args.clone()).ok()?;
    MachineHost::validate_name(&req.name).ok()?;
    Some((None, json!({"computer_id": id, "name": req.name})))
}

fn replace_grants_intent(parts: &[&str], args: &Value) -> Option<(Option<String>, Value)> {
    let ["", "v1", "auth", "issuers", id, "grants"] = parts else { return None; };
    let req: GrantsInput = serde_json::from_value(args.clone()).ok()?;
    let count = req.capabilities.len();
    let capabilities: BTreeSet<String> = req.capabilities.into_iter().collect();
    if capabilities.len() != count || !capabilities_valid(&capabilities) { return None; }
    let mut out = json!({"issuer_id": id, "capabilities": capabilities});
    if let Some(value) = req.all_projects { out["all_projects"] = json!(value); }
    Some((None, out))
}

#[cfg(test)]
#[path = "owner_intent_tests.rs"]
mod tests;
