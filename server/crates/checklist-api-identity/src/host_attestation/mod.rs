//! Policy at the existing machine-attested agent endpoints. The trusted
//! machine performs OS and provider verification before it signs.

use checklist_domain::identity::BrokerBinding;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::{Challenge, Credentials, RefreshFinish};
use checklist_store_runtime::identity::{AgentEnroll, IdentityService};
use uuid::Uuid;

pub async fn challenge(
    service: &IdentityService,
    bearer: &str,
    binding: &BrokerBinding,
) -> Result<Challenge, AuthError> {
    check_scope(binding)?;
    service.agent_challenge(bearer, binding).await
}

pub async fn enroll(
    service: &IdentityService,
    bearer: &str,
    request: AgentEnroll,
) -> Result<Credentials, AuthError> {
    check_scope(&request.binding)?;
    service.enroll_agent(bearer, request).await
}

pub async fn refresh(
    service: &IdentityService,
    bearer: &str,
    request: RefreshFinish,
) -> Result<Credentials, AuthError> {
    if let Some(binding) = &request.binding {
        check_scope(binding)?;
    }
    service.finish_refresh(bearer, request).await
}

fn check_scope(binding: &BrokerBinding) -> Result<(), Error> {
    let provider = match binding.binding_scope.as_str() {
        "claude_cli" => "claude",
        "codex_cli" => "codex",
        _ => return Ok(()),
    };
    if binding.provider != provider
        || binding.subagent.is_some()
        || binding.parent_session.is_some()
        || !Uuid::parse_str(&binding.conversation)
            .is_ok_and(|id| !id.is_nil() && id.hyphenated().to_string() == binding.conversation)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
