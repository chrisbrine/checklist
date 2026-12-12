//! Policy at the existing machine-attested agent endpoints. The trusted
//! machine performs OS and provider verification before it signs.

use axum::http::HeaderMap;
use checklist_domain::identity::{BrokerBinding, MachineHost, identifier_valid};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::{Challenge, Credentials, RefreshFinish};
use checklist_store_runtime::identity::{AgentEnroll, IdentityService};
use uuid::Uuid;

pub fn reported_host(headers: &HeaderMap) -> Result<Option<MachineHost>, Error> {
    crate::identity::field(headers, "checklist-host")?
        .map(|value| MachineHost::from_report_header(value).map_err(|_| Error::InvalidInput))
        .transpose()
}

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
    enroll_reporting(service, bearer, request, None).await
}

pub(crate) async fn enroll_reporting(
    service: &IdentityService,
    bearer: &str,
    request: AgentEnroll,
    host: Option<&MachineHost>,
) -> Result<Credentials, AuthError> {
    check_scope(&request.binding)?;
    match host {
        Some(host) => {
            service
                .enroll_agent_reporting(bearer, request, None, Some(host))
                .await
        }
        None => service.enroll_agent(bearer, request).await,
    }
}

pub async fn refresh(
    service: &IdentityService,
    bearer: &str,
    request: RefreshFinish,
) -> Result<Credentials, AuthError> {
    refresh_reporting(service, bearer, request, None).await
}

pub(crate) async fn refresh_reporting(
    service: &IdentityService,
    bearer: &str,
    request: RefreshFinish,
    host: Option<&MachineHost>,
) -> Result<Credentials, AuthError> {
    if let Some(binding) = &request.binding {
        check_scope(binding)?;
    }
    service
        .finish_refresh_reporting(bearer, request, host)
        .await
}

fn check_scope(binding: &BrokerBinding) -> Result<(), Error> {
    let provider = match binding.binding_scope.as_str() {
        "claude_cli" | "claude_container" => "claude",
        "codex_cli" | "codex_container" => "codex",
        "gemini_container" => "gemini",
        _ => return Ok(()),
    };
    let lineage_valid = match (
        binding.subagent.as_deref(),
        binding.parent_session.as_deref(),
    ) {
        (None, None) => true,
        (Some(subagent), Some(parent)) => {
            binding.is_container() && identifier_valid(subagent) && canonical_uuid(parent)
        }
        _ => false,
    };
    if binding.provider != provider || !lineage_valid || !canonical_uuid(&binding.conversation) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.hyphenated().to_string() == value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use checklist_domain::identity::encode_secret;

    #[test]
    fn host_report_header_is_optional_single_and_strict() {
        let mut headers = HeaderMap::new();
        assert!(reported_host(&headers).unwrap().is_none());
        let payload = r#"{"computer_id":"00000000-0000-0000-0000-000000000001","name":"Nalgrove","platform":"linux"}"#;
        let header = HeaderValue::from_str(&encode_secret(payload.as_bytes())).unwrap();
        headers.insert("checklist-host", header.clone());
        assert_eq!(reported_host(&headers).unwrap().unwrap().name, "Nalgrove");
        headers.append("checklist-host", header);
        assert!(matches!(reported_host(&headers), Err(Error::InvalidInput)));
        for value in [
            "e30=".to_owned(),
            "A".repeat(4097),
            encode_secret(payload.replace("linux", "windows").as_bytes()),
            encode_secret(
                payload
                    .replace("\"name\":", "\"name\":\"other\",\"name\":")
                    .as_bytes(),
            ),
        ] {
            headers.insert("checklist-host", HeaderValue::from_str(&value).unwrap());
            assert!(matches!(reported_host(&headers), Err(Error::InvalidInput)));
        }
    }
}
