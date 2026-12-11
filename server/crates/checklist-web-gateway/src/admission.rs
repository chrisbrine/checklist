use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use subtle::ConstantTimeEq;

use crate::{Failure, Result, config::Config, private, wire};

const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;
pub(crate) const SESSION_COOKIE: &str = "__Host-checklist-session";
pub(crate) const HEALTH_PATH: &str = "/_health/ready";

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Session,
    Projects,
    Bootstrap,
    Tickets,
    Events,
}

impl Route {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Projects => "projects",
            Self::Bootstrap => "bootstrap",
            Self::Tickets => "tickets",
            Self::Events => "events",
        }
    }
}

pub(crate) struct ReadRequest<'a> {
    pub(crate) route: Route,
    pub(crate) path: &'a str,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) cookie: Option<&'a str>,
    pub(crate) last_event_id: Option<&'a str>,
}

pub(crate) fn edge_token(config: &Config) -> Result<Vec<u8>> {
    let file =
        private::open_private(&config.edge_token_file)?.ok_or(Failure("missing edge secret"))?;
    let raw = private::read_bounded(file, 257)?;
    let token = raw.strip_suffix(b"\n").unwrap_or(&raw);
    if !(32..=256).contains(&token.len())
        || !token
            .iter()
            .all(|byte| byte.is_ascii_graphic() && *byte != b',')
    {
        return Err(Failure("invalid edge secret format"));
    }
    Ok(token.to_vec())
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

fn browser(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    let exact = [
        (
            "x-checklist-verified-origin",
            config.expected_browser_origin.as_str(),
        ),
        ("x-checklist-verified-user", config.expected_login.as_str()),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "cors"),
        ("sec-fetch-dest", "empty"),
    ];
    for (name, expected) in exact {
        if singleton(headers, name)? != Some(expected) {
            return Err(FORBIDDEN);
        }
    }
    if singleton(headers, "origin")?.is_some_and(|value| value != config.expected_browser_origin)
        || singleton(headers, "content-length")?.is_some_and(|value| value != "0")
        || has_override(headers)
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

pub(crate) fn target_valid(uri: &Uri) -> bool {
    let path = uri.path();
    uri.scheme().is_none()
        && uri.authority().is_none()
        && !path.contains(['%', '\\'])
        && (path == "/"
            || path
                .split('/')
                .skip(1)
                .all(|segment| !matches!(segment, "" | "." | "..")))
}

pub(crate) fn read<'a>(
    method: &Method,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    config: &Config,
) -> Result<ReadRequest<'a>, StatusCode> {
    browser(headers, config)?;
    let path = uri.path();
    let route = route(method, path)?;
    let query = query(route, uri.query())?;
    let cookie = singleton(headers, header::COOKIE.as_str())?
        .map(cookie_value)
        .transpose()?;
    let last_event_id = singleton(headers, "last-event-id")?;
    if last_event_id.is_some_and(|cursor| {
        !matches!(route, Route::Events) || !query.is_empty() || !cursor_valid(cursor)
    }) {
        return Err(FORBIDDEN);
    }
    Ok(ReadRequest {
        route,
        path,
        query,
        cookie,
        last_event_id,
    })
}

fn has_override(headers: &HeaderMap) -> bool {
    [
        "x-http-method-override",
        "x-http-method",
        "x-method-override",
        "method-override",
        "transfer-encoding",
        "upgrade",
    ]
    .iter()
    .any(|name| headers.contains_key(*name))
}

fn route(method: &Method, path: &str) -> Result<Route, StatusCode> {
    if [
        "/mcp",
        "/v1/auth",
        "/v1/command-admissions",
        "/v1/agents",
        "/v1/backups",
    ]
    .iter()
    .any(|prefix| family(path, prefix))
        || path == "/v1/workspace"
        || (method == Method::POST && family(path, "/v1/commands"))
    {
        return Err(FORBIDDEN);
    }
    if method != Method::GET {
        return Err(NOT_FOUND);
    }
    match path {
        "/v1/web/session" => Ok(Route::Session),
        "/v1/projects" => Ok(Route::Projects),
        "/v1/workspace/bootstrap" => Ok(Route::Bootstrap),
        "/v1/events" => Ok(Route::Events),
        _ if path
            .strip_prefix("/v1/projects/")
            .and_then(|rest| rest.strip_suffix("/tickets"))
            .is_some_and(project_id_valid) =>
        {
            Ok(Route::Tickets)
        }
        _ => Err(NOT_FOUND),
    }
}

fn family(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn project_id_valid(value: &str) -> bool {
    checklist_domain::browser_selector::valid(value)
}

fn urlsafe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

pub(crate) fn cursor_valid(value: &str) -> bool {
    (1..=4096).contains(&value.len()) && value.bytes().all(urlsafe)
}

fn query(route: Route, raw: Option<&str>) -> Result<Vec<(String, String)>, StatusCode> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.len() > 4128 {
        return Err(FORBIDDEN);
    }
    let mut pairs = Vec::new();
    for pair in raw.split('&') {
        let (key, value) = pair.split_once('=').ok_or(FORBIDDEN)?;
        if !query_value(route, key, value) || pairs.iter().any(|(name, _)| name == key) {
            return Err(FORBIDDEN);
        }
        pairs.push((key.to_owned(), value.to_owned()));
    }
    Ok(pairs)
}

fn query_value(route: Route, key: &str, value: &str) -> bool {
    match (route, key) {
        (Route::Tickets | Route::Events, "cursor") => cursor_valid(value),
        (Route::Tickets, "limit") => value
            .parse::<u16>()
            .is_ok_and(|limit| (1..=100).contains(&limit) && limit.to_string() == value),
        _ => false,
    }
}

fn cookie_value(header: &str) -> Result<&str, StatusCode> {
    let value = header
        .strip_prefix(SESSION_COOKIE)
        .and_then(|value| value.strip_prefix('='))
        .filter(|value| wire::opaque(value, 32))
        .ok_or(FORBIDDEN)?;
    Ok(value)
}

fn singleton<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, StatusCode> {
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
