use super::{BrowserApi, BrowserRoute, bearer};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, header},
    response::Response,
};
use checklist_domain::json_input::decode;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::RefreshFinish;
use serde::Deserialize;
use serde_json::{Value, to_value};
use uuid::Uuid;

const CREDENTIAL_BODY_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRefreshFinish {
    challenge_id: Uuid,
    command_id: Uuid,
    signature: checklist_domain::identity::Signature,
}

pub(super) async fn exchange(State(api): State<BrowserApi>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        checklist_api_base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
        let route =
            BrowserRoute::recognize(&parts.method, parts.uri.path()).ok_or(Error::NotFound)?;
        let body = to_bytes(body, CREDENTIAL_BODY_BYTES)
            .await
            .map_err(|_| Error::InvalidInput)?;
        credential_request(&api, route, &parts.headers, &body).await
    }
    .await;
    api.reply(&parts.extensions, result)
}

async fn credential_request(
    api: &BrowserApi,
    route: BrowserRoute,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Value, AuthError> {
    let credentials = api.identity.credentials();
    let refresh = credential_bearer(route, headers)?;
    let peer = api.peer(headers)?;
    let result = match route {
        BrowserRoute::PairChallenge => {
            let start = decode(body).map_err(|_| Error::InvalidInput)?;
            to_value(
                credentials
                    .browser_pair_challenge(start, peer)
                    .await
                    .map_err(AuthError::credential)?,
            )
        }
        BrowserRoute::PairFinish => {
            let finish = decode(body).map_err(|_| Error::InvalidInput)?;
            to_value(
                credentials
                    .browser_pair_finish(finish, peer)
                    .await
                    .map_err(AuthError::credential)?,
            )
        }
        _ => return refresh_request(credentials, route, refresh, peer, body).await,
    };
    result.map_err(|_| Error::Conflict.into())
}

async fn refresh_request(
    credentials: &checklist_store_identity::CredentialsStore,
    route: BrowserRoute,
    refresh: Option<&str>,
    peer: checklist_store_identity::browser::BrowserPeer<'_>,
    body: &[u8],
) -> Result<Value, AuthError> {
    let result = match route {
        BrowserRoute::RefreshChallenge if body.is_empty() => to_value(
            credentials
                .browser_refresh_challenge(refresh.ok_or(Error::InvalidInput)?, peer)
                .await?,
        ),
        BrowserRoute::RefreshFinish => {
            let request = decode_refresh(body)?;
            to_value(
                credentials
                    .browser_refresh_finish(refresh.ok_or(Error::InvalidInput)?, request, peer)
                    .await?,
            )
        }
        _ => return Err(Error::InvalidInput.into()),
    };
    result.map_err(|_| Error::Conflict.into())
}

fn credential_bearer(route: BrowserRoute, headers: &HeaderMap) -> Result<Option<&str>, AuthError> {
    if matches!(
        route,
        BrowserRoute::PairChallenge | BrowserRoute::PairFinish
    ) && headers.contains_key(header::AUTHORIZATION)
    {
        return Err(Error::Unauthorized.into());
    }
    let refresh = match route {
        BrowserRoute::RefreshChallenge | BrowserRoute::RefreshFinish => Some(bearer(headers)?),
        _ => None,
    };
    if refresh.is_some_and(|token| !token.starts_with("browser.refresh.")) {
        return Err(Error::Unauthorized.into());
    }
    Ok(refresh)
}

fn decode_refresh(body: &[u8]) -> Result<RefreshFinish, Error> {
    let finish: BrowserRefreshFinish = decode(body).map_err(|_| Error::InvalidInput)?;
    Ok(RefreshFinish {
        challenge_id: finish.challenge_id,
        command_id: finish.command_id,
        signature: finish.signature,
        binding: None,
    })
}
