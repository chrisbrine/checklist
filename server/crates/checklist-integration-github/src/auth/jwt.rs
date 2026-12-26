//! RS256 JWT minting for GitHub Apps and installation discovery helpers.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use checklist_integration_core::{EdgeRequestContext, SourceError};
use reqwest::Method;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use time::OffsetDateTime;

use crate::app_manifest::app_install_url;
use crate::auth::GitHubAppCredential;
use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind};
use crate::wire::GhInstallation;

const JWT_IAT_SKEW_SECONDS: i64 = 60;
const JWT_LIFETIME_SECONDS: i64 = 540;

pub(super) struct ResolvedInstallation {
    pub(super) id: u64,
    pub(super) account_login: Option<String>,
    pub(super) permissions: BTreeMap<String, String>,
}

/// Mint a GitHub App RS256 JWT valid for 9 minutes (with 60-second clock-drift leeway).
pub fn mint_app_jwt(
    app_id: u64,
    private_key_pem: &str,
    now: OffsetDateTime,
) -> Result<String, SourceError> {
    if app_id == 0 {
        return Err(SourceError::InvalidInput {
            field: "app_id",
            message: "GitHub App ID must be positive".to_owned(),
        });
    }
    let key_pair = parse_rsa_key_pair(private_key_pem)?;
    let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let iat = now.unix_timestamp().saturating_sub(JWT_IAT_SKEW_SECONDS);
    let exp = now.unix_timestamp().saturating_add(JWT_LIFETIME_SECONDS);
    let payload = serde_json::json!({
        "iat": iat,
        "exp": exp,
        "iss": app_id.to_string(),
    });
    let payload_bytes = serde_json::to_vec(&payload).map_err(|err| SourceError::InvalidInput {
        field: "jwt_payload",
        message: format!("failed encoding JWT payload: {err}"),
    })?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");
    let rng = SystemRandom::new();
    let mut signature = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(
            &RSA_PKCS1_SHA256,
            &rng,
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| SourceError::CredentialRejected {
            message: "failed signing GitHub App JWT with RSA private key".to_owned(),
        })?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature);
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn parse_rsa_key_pair(pem: &str) -> Result<RsaKeyPair, SourceError> {
    let trimmed = pem.trim();
    if let Some(der) = decode_pem_block(trimmed, "RSA PRIVATE KEY") {
        return RsaKeyPair::from_der(&der).map_err(|_| SourceError::CredentialRejected {
            message: "invalid PKCS#1 RSA private key for GitHub App".to_owned(),
        });
    }
    if let Some(der) = decode_pem_block(trimmed, "PRIVATE KEY") {
        return RsaKeyPair::from_pkcs8(&der).map_err(|_| SourceError::CredentialRejected {
            message: "invalid PKCS#8 RSA private key for GitHub App".to_owned(),
        });
    }
    Err(SourceError::CredentialRejected {
        message: "GitHub App private key must be PKCS#1 or PKCS#8 PEM".to_owned(),
    })
}

fn decode_pem_block(pem: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let (_, after_begin) = pem.split_once(&begin)?;
    let (body, _) = after_begin.split_once(&end)?;
    let compact: String = body.chars().filter(|ch| !ch.is_whitespace()).collect();
    STANDARD.decode(compact.as_bytes()).ok()
}

pub(super) async fn resolve_installation(
    http: &GitHubHttpClient,
    ctx: &EdgeRequestContext,
    app_cred: &GitHubAppCredential,
    jwt_token: &str,
) -> Result<ResolvedInstallation, SourceError> {
    if let Some(inst_id) = app_cred.installation_id {
        let resp = http
            .send_api(
                ctx,
                ApiRequest {
                    method: Method::GET,
                    path_and_query: format!("/app/installations/{inst_id}"),
                    bearer_token: Some(jwt_token),
                    if_none_match: None,
                    json_body: None,
                    not_found: NotFoundKind::Installation,
                },
            )
            .await
            .map_err(|err| attach_install_url(err, app_cred.app_slug.as_deref()))?;
        let inst: GhInstallation = GitHubHttpClient::parse_json(&resp.body)?;
        return finalize_installation(inst, app_cred.account_login.as_deref());
    }
    let resp = http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::GET,
                path_and_query: "/app/installations?per_page=10".to_owned(),
                bearer_token: Some(jwt_token),
                if_none_match: None,
                json_body: None,
                not_found: NotFoundKind::Installation,
            },
        )
        .await?;
    let installations: Vec<GhInstallation> = GitHubHttpClient::parse_json(&resp.body)?;
    let Some(first) = installations.into_iter().next() else {
        return Err(SourceError::InstallationMissing {
            install_url: app_cred.app_slug.as_deref().map(app_install_url),
            message: "GitHub App is not installed on any repository yet".to_owned(),
        });
    };
    finalize_installation(first, app_cred.account_login.as_deref())
}

fn finalize_installation(
    inst: GhInstallation,
    fallback_login: Option<&str>,
) -> Result<ResolvedInstallation, SourceError> {
    if inst.suspended_at.is_some() {
        return Err(SourceError::CredentialRejected {
            message: "GitHub App installation is suspended".to_owned(),
        });
    }
    let account_login = inst
        .account
        .map(|a| a.login)
        .or_else(|| fallback_login.map(ToOwned::to_owned));
    let _slug = inst.app_slug;
    Ok(ResolvedInstallation {
        id: inst.id,
        account_login,
        permissions: inst.permissions,
    })
}

fn attach_install_url(err: SourceError, app_slug: Option<&str>) -> SourceError {
    match err {
        SourceError::InstallationMissing {
            install_url: None,
            message,
        } => SourceError::InstallationMissing {
            install_url: app_slug.map(app_install_url),
            message,
        },
        other => other,
    }
}
