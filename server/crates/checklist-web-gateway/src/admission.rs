mod owner;
pub(crate) use owner::{owner_upload_put, owner_write, target_valid};

use crate::browser_protocol::{ReadQuery, strong_etag};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
pub(crate) use checklist_domain::gateway_metrics::{
    GatewayCaller as Caller, GatewayRoute as Route,
};
use checklist_domain::{
    browser_write::is_owner_read_path,
    gateway_metrics::{
        recognize_gateway_read_route, strip_session_cookie, valid_edge_secret_bytes,
        valid_last_event_id_usage,
    },
};
use subtle::ConstantTimeEq;

use crate::{Failure, Result, config::Config, private, wire};

const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
pub(crate) const SESSION_COOKIE: &str = "__Host-checklist-session";
pub(crate) const HEALTH_PATH: &str = "/_health/ready";

pub(crate) struct ReadRequest<'a> {
    pub(crate) route: Route,
    pub(crate) caller: Caller,
    pub(crate) login: &'a str,
    pub(crate) path: &'a str,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) cookie: Option<&'a str>,
    pub(crate) byte_limit: usize,
    pub(crate) received_text: bool,
    pub(crate) validator: Option<&'a str>,
    pub(crate) last_event_id: Option<&'a str>,
}

pub(crate) fn edge_token(config: &Config) -> Result<Vec<u8>> {
    let file =
        private::open_private(&config.edge_token_file)?.ok_or(Failure("missing edge secret"))?;
    let raw = private::read_bounded(file, 257)?;
    valid_edge_secret_bytes(&raw).ok_or(Failure("invalid edge secret format"))
}

pub(crate) fn edge(headers: &HeaderMap, config: &Config, token: &[u8]) -> Result<(), StatusCode> {
    if singleton(headers, header::HOST.as_str())? != Some(config.expected_browser_host.as_str())
        || !singleton(headers, "x-checklist-edge-token")?
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token)))
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

fn browser<'a>(headers: &'a HeaderMap, config: &Config) -> Result<(Caller, &'a str), StatusCode> {
    let caller = verified_caller(headers, config)?;
    request_shape(headers, config)?;
    fetch_json(headers)?;
    Ok(caller)
}

fn fetch_json(headers: &HeaderMap) -> Result<(), StatusCode> {
    if singleton(headers, "sec-fetch-mode")? != Some("cors")
        || singleton(headers, "sec-fetch-dest")? != Some("empty")
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

pub(crate) fn browser_peer(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    verified_peer(headers, config)?;
    request_shape(headers, config)
}

fn request_shape(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    if singleton(headers, "origin")?.is_some_and(|value| value != config.expected_browser_origin)
        || singleton(headers, "content-length")?.is_some_and(|value| value != "0")
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

/// Media and owner writes stay with the owner login; the probe never reaches them.
fn verified_peer(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    match verified_caller(headers, config)? {
        (Caller::Owner, _) => Ok(()),
        (Caller::Probe, _) => Err(FORBIDDEN),
    }
}

fn verified_caller<'a>(
    headers: &'a HeaderMap,
    config: &Config,
) -> Result<(Caller, &'a str), StatusCode> {
    let user = singleton(headers, "x-checklist-verified-user")?.ok_or(FORBIDDEN)?;
    let caller = if user == config.expected_login {
        Caller::Owner
    } else if config.probe_login.as_deref() == Some(user) {
        Caller::Probe
    } else {
        return Err(FORBIDDEN);
    };
    if singleton(headers, "x-checklist-verified-origin")?
        != Some(config.expected_browser_origin.as_str())
        || singleton(headers, "sec-fetch-site")? != Some("same-origin")
        || owner::has_override(headers)
    {
        return Err(FORBIDDEN);
    }
    Ok((caller, user))
}

pub(crate) fn require_csrf(headers: &HeaderMap, expected: &str) -> Result<(), StatusCode> {
    if !singleton(headers, "x-checklist-web-csrf")?
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(expected.as_bytes())))
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Result<Option<&str>, StatusCode> {
    singleton(headers, header::COOKIE.as_str())?
        .map(cookie_value)
        .transpose()
}

pub(crate) fn read<'a>(
    method: &Method,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    config: &Config,
) -> Result<ReadRequest<'a>, StatusCode> {
    let (caller, login) = browser(headers, config)?;
    let path = uri.path();
    let route = route(method, path)?;
    if matches!(route, Route::OwnerRead) {
        return owner::owner_read_request(route, caller, login, uri, headers, config);
    }
    if caller == Caller::Probe && !route.probe_allowed() {
        return Err(FORBIDDEN);
    }
    let kind = route.kind().ok_or(FORBIDDEN)?;
    let input = ReadQuery::parse(kind, uri.query()).map_err(|_| StatusCode::BAD_REQUEST)?;
    let query: Vec<_> = input
        .pairs()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let validator = kind
        .cacheable(&input)
        .then(|| {
            singleton(headers, header::IF_NONE_MATCH.as_str())
                .ok()
                .flatten()
        })
        .flatten()
        .filter(|tag| strong_etag(tag))
        .filter(|_| !matches!(route, Route::Session));
    let cookie = session_cookie(headers)?;
    let last_event_id = singleton(headers, "last-event-id")?;
    if last_event_id.is_some_and(|c| {
        !valid_last_event_id_usage(matches!(route, Route::Events), query.is_empty(), c)
    }) {
        return Err(FORBIDDEN);
    }
    Ok(ReadRequest {
        route,
        caller,
        login,
        path,
        query,
        cookie,
        last_event_id,
        validator,
        byte_limit: kind.byte_limit(&input),
        received_text: input.has("message_id"),
    })
}

fn route(method: &Method, path: &str) -> Result<Route, StatusCode> {
    recognize_gateway_read_route(method == Method::GET, path, is_owner_read_path(path))
        .map_err(|code| StatusCode::from_u16(code).unwrap_or(FORBIDDEN))
}

fn cookie_value(header: &str) -> Result<&str, StatusCode> {
    strip_session_cookie(header, SESSION_COOKIE)
        .filter(|value| wire::opaque(value, 32))
        .ok_or(FORBIDDEN)
}

pub(crate) fn singleton<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a str>, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|value| value.to_str().map_err(|_| FORBIDDEN))
        .transpose()?;
    if values.next().is_some() {
        return Err(FORBIDDEN);
    }
    Ok(first)
}
