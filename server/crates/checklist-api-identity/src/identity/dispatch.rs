use super::{Route, Routes, bearer, field, owner_headers};
use crate::host_attestation::{self, reported_host};
use axum::http::HeaderMap;
use checklist_domain::identity::{
    Audience, BrokerBinding, ConversationProofTarget, Digest, EnrollmentPurpose, EnrollmentTarget,
    MachineApproval, MachineHost, capabilities_valid, capability_is_full,
};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::{PairFinish, PairStart, ReauthenticateFinish, RefreshFinish};
use checklist_store_runtime::identity::{
    AgentEnroll, IdentityService, Mutation, OwnerHeaders, SetupChallenge, SetupFinish,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

mod grants;
mod host;

pub(super) async fn dispatch(
    state: &Routes,
    route: Route,
    issuer: Option<&str>,
    project: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let service = &state.service;
    match route {
        Route::PairChallenge(audience) => data(
            service
                .pair_challenge(audience, typed::<PairStart>(body)?)
                .await?,
        ),
        Route::PairFinish(audience) => data(
            service
                .finish_pair(audience, typed::<PairFinish>(body)?)
                .await?,
        ),
        Route::OwnerChallenge => {
            let request: OwnerChallenge = typed(body)?;
            data(
                service
                    .owner_challenge(
                        bearer(headers)?,
                        &request.method,
                        request.project_id.as_deref(),
                        request.command_id,
                        request.payload_sha256,
                    )
                    .await?,
            )
        }
        Route::OwnerReauthChallenge => {
            let request: ReauthenticateStart = typed(body)?;
            data(service.reauth_challenge(&request.issuer_id).await?)
        }
        Route::OwnerReauthFinish => data(
            service
                .finish_reauth(typed::<ReauthenticateFinish>(body)?)
                .await?,
        ),
        Route::AgentChallenge
        | Route::AgentEnroll
        | Route::RefreshChallenge
        | Route::RefreshFinish => agent_session(state, route, headers, body).await,
        Route::Mint => mint(service, headers, body).await,
        Route::OwnerEnrollment | Route::MachineEnrollment | Route::KeyApproval => {
            approve(state, route, issuer, headers, body).await
        }
        Route::RevokeIssuer | Route::RevokeGrant => {
            revoke_access(service, issuer, project, headers, body).await
        }
        Route::AssociateHost | Route::RenameHost => {
            host::update(service, route, issuer, headers, body).await
        }
        Route::ReplaceMachineGrants => grants::replace(state, issuer, headers, body).await,
    }
}

async fn agent_session(
    state: &Routes,
    route: Route,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let service = &state.service;
    match route {
        Route::AgentChallenge => agent_challenge(state, bearer(headers)?, body).await,
        Route::AgentEnroll => {
            agent_enroll(
                state,
                bearer(headers)?,
                body,
                reported_host(headers)?.as_ref(),
            )
            .await
        }
        Route::RefreshChallenge => {
            empty(&body)?;
            data(service.refresh_challenge(bearer(headers)?).await?)
        }
        Route::RefreshFinish => data(
            host_attestation::refresh_reporting(
                service,
                bearer(headers)?,
                typed::<RefreshFinish>(body)?,
                reported_host(headers)?.as_ref(),
            )
            .await?,
        ),
        _ => unreachable!("matched agent session routes"),
    }
}

async fn agent_challenge(state: &Routes, access: &str, body: Value) -> Result<Value, AuthError> {
    let service = &state.service;
    if body.get("setup").is_some() {
        return data(
            service
                .project_setup_challenge(access, typed::<SetupChallenge>(body)?)
                .await?,
        );
    }
    if body.get("conversation_proof").is_some() {
        let request: ConversationProofChallenge = typed(body)?;
        validate_grant(state.known_capability, &request.binding.capabilities)?;
        return service
            .conversation_proof_challenge(
                access,
                &request.binding,
                &request.conversation_proof,
                &request.opening_key,
            )
            .await;
    }
    let binding: BrokerBinding = typed(body)?;
    validate_grant(state.known_capability, &binding.capabilities)?;
    data(crate::host_attestation::challenge(service, access, &binding).await?)
}

async fn agent_enroll(
    state: &Routes,
    access: &str,
    body: Value,
    host: Option<&MachineHost>,
) -> Result<Value, AuthError> {
    let service = &state.service;
    if body.get("setup").is_some() {
        return data(
            service
                .finish_project_setup(access, typed::<SetupFinish>(body)?, host)
                .await?,
        );
    }
    if body.get("conversation_proof").is_some() {
        let request: ConversationProofEnrollment = typed(body)?;
        validate_grant(
            state.known_capability,
            &request.enrollment.binding.capabilities,
        )?;
        return data(
            service
                .enroll_agent_reporting(
                    access,
                    request.enrollment,
                    Some(&request.conversation_proof),
                    host,
                )
                .await?,
        );
    }
    let request: AgentEnroll = typed(body)?;
    validate_grant(state.known_capability, &request.binding.capabilities)?;
    data(host_attestation::enroll_reporting(service, access, request, host).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationProofChallenge {
    binding: BrokerBinding,
    conversation_proof: ConversationProofTarget,
    opening_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationProofEnrollment {
    enrollment: AgentEnroll,
    conversation_proof: ConversationProofTarget,
}

async fn mint(
    service: &IdentityService,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    empty(&body)?;
    let token = bearer(headers)?;
    let audience = match token.split_once('.').map(|(audience, _)| audience) {
        Some("owner") => Audience::Owner,
        Some("agent") => Audience::Agent,
        Some("machine") => Audience::Machine,
        _ => return Err(AuthError::Unauthenticated),
    };
    let admission = service.mint(token, audience).await?;
    Ok(json!({"command_id":admission.command_id.as_uuid(),"command_admission":admission.proof()}))
}

async fn approve(
    state: &Routes,
    route: Route,
    issuer: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let request: Enrollment = typed(body)?;
    let requested = match route {
        Route::OwnerEnrollment => EnrollmentPurpose::AdditionalOwner,
        Route::MachineEnrollment => EnrollmentPurpose::MachineEnroll,
        Route::KeyApproval => {
            if issuer != Some(request.target.issuer_id.as_str())
                || !matches!(
                    request.purpose,
                    EnrollmentPurpose::MachineKeyRotation | EnrollmentPurpose::OwnerKeyRotation
                )
            {
                return Err(Error::InvalidInput.into());
            }
            request.purpose
        }
        _ => unreachable!("matched enrollment routes"),
    };
    if request.purpose != requested {
        return Err(Error::InvalidInput.into());
    }
    if let Some(approval) = &request.machine {
        for workspace in &approval.workspaces {
            validate_grant(state.known_capability, &workspace.capabilities)?;
        }
    }
    let signature = owner_headers(headers)?;
    let (receipt, issued) = state
        .service
        .approve_enrollment(
            bearer(headers)?,
            mutation(headers, signature.as_ref())?,
            request.target,
            request.machine,
            requested,
        )
        .await?;
    receipt_json(receipt, issued.map(|item| json!(item)))
}

fn validate_grant(known: fn(&str) -> bool, capabilities: &BTreeSet<String>) -> Result<(), Error> {
    if capabilities_valid(capabilities)
        && (capability_is_full(capabilities) || capabilities.iter().all(|name| known(name)))
    {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

async fn revoke_access(
    service: &IdentityService,
    issuer: Option<&str>,
    project: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    empty(&body)?;
    let signature = owner_headers(headers)?;
    let signed = mutation(headers, signature.as_ref())?;
    let token = bearer(headers)?;
    let issuer = issuer.ok_or(Error::InvalidInput)?;
    let receipt = if let Some(project) = project {
        service.revoke_grant(token, signed, project, issuer).await?
    } else {
        service.revoke_issuer(token, signed, issuer).await?
    };
    receipt_json(receipt, None)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerChallenge {
    method: String,
    project_id: Option<String>,
    command_id: Uuid,
    payload_sha256: Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReauthenticateStart {
    issuer_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    purpose: EnrollmentPurpose,
    target: EnrollmentTarget,
    machine: Option<MachineApproval>,
}

fn mutation<'a>(
    headers: &'a HeaderMap,
    signature: Option<&'a OwnerHeaders>,
) -> Result<Mutation<'a>, Error> {
    Ok(Mutation {
        command_id: field(headers, "checklist-command-id")?.ok_or(Error::AdmissionRequired)?,
        admission: field(headers, "checklist-command-admission")?,
        signature,
    })
}

fn typed<T: DeserializeOwned>(body: Value) -> Result<T, Error> {
    serde_json::from_value(body).map_err(|_| Error::InvalidInput)
}

fn empty(body: &Value) -> Result<(), Error> {
    if body.is_null() || body.as_object().is_some_and(|fields| fields.is_empty()) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn data(value: impl Serialize) -> Result<Value, AuthError> {
    let value = serde_json::to_value(value).map_err(|_| Error::Conflict)?;
    Ok(json!({"data":value}))
}

fn receipt_json(receipt: Receipt, capability: Option<Value>) -> Result<Value, AuthError> {
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) = receipt.outcome
    else {
        return Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into());
    };
    Ok(
        json!({"data":capability.unwrap_or(value),"command_id":receipt.command_id,"command_outcome":"succeeded"}),
    )
}
