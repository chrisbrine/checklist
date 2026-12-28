//! In-process fake GitHub REST API (`2022-11-28`) server core, auth and App/repo routes.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use checklist_integration_github::{GITHUB_API_VERSION, GitHubClientConfig, GitHubIssueSource};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::fixtures;
use crate::server_issues;

pub(crate) const PAT_VALID: &str = "github_pat_valid_token";
pub(crate) const PAT_REJECTED: &str = "github_pat_rejected";
pub(crate) const PAT_EXPIRED: &str = "github_pat_expired";
pub(crate) const PAT_MISSING_PERMS: &str = "github_pat_missing_perms";
pub(crate) const PAT_APPROVAL_PENDING: &str = "github_pat_approval_pending";
pub(crate) const APP_TOKEN_PREFIX: &str = "ghs_minted_";
pub(crate) const ETAG_SUDOKU: &str = "\"sudoku-etag-v1\"";

#[derive(Clone)]
pub(crate) struct FakeGitHubState {
    pub(crate) inner: Arc<Mutex<InnerState>>,
}

pub(crate) struct InnerState {
    pub(crate) issues: BTreeMap<u64, Value>,
    pub(crate) comments: BTreeMap<u64, Vec<Value>>,
    pub(crate) next_comment_id: u64,
    pub(crate) app_token_mints: u32,
    pub(crate) app_token_expiry: String,
    pub(crate) installation_installed: bool,
    pub(crate) installation_permissions: BTreeMap<String, String>,
    pub(crate) rate_limit_mode_403: bool,
    pub(crate) attachment_auth_log: Vec<(String, bool)>,
    pub(crate) patch_log: Vec<(u64, Value)>,
}

impl FakeGitHubState {
    pub(crate) fn new() -> Self {
        let mut issues = BTreeMap::new();
        for issue in fixtures::initial_issues() {
            let num = issue["number"].as_u64().expect("issue number");
            issues.insert(num, issue);
        }
        let comments = BTreeMap::from([(101, fixtures::initial_comments_101())]);
        let installation_permissions = BTreeMap::from([
            ("issues".to_owned(), "write".to_owned()),
            ("metadata".to_owned(), "read".to_owned()),
        ]);
        Self {
            inner: Arc::new(Mutex::new(InnerState {
                issues,
                comments,
                next_comment_id: 9100,
                app_token_mints: 0,
                app_token_expiry: "2026-12-26T11:30:00Z".to_owned(),
                installation_installed: true,
                installation_permissions,
                rate_limit_mode_403: false,
                attachment_auth_log: Vec::new(),
                patch_log: Vec::new(),
            })),
        }
    }

    pub(crate) async fn set_app_token_expiry(&self, iso: &str) {
        self.inner.lock().await.app_token_expiry = iso.to_owned();
    }

    pub(crate) async fn set_installation_installed(&self, installed: bool) {
        self.inner.lock().await.installation_installed = installed;
    }

    pub(crate) async fn set_installation_permissions(&self, perms: BTreeMap<String, String>) {
        self.inner.lock().await.installation_permissions = perms;
    }

    pub(crate) async fn set_rate_limit_mode_403(&self, enabled: bool) {
        self.inner.lock().await.rate_limit_mode_403 = enabled;
    }

    pub(crate) async fn app_token_mints(&self) -> u32 {
        self.inner.lock().await.app_token_mints
    }

    pub(crate) async fn attachment_auth_log(&self) -> Vec<(String, bool)> {
        self.inner.lock().await.attachment_auth_log.clone()
    }

    pub(crate) async fn patch_log(&self) -> Vec<(u64, Value)> {
        self.inner.lock().await.patch_log.clone()
    }
}

pub(crate) struct FakeGitHubServer {
    pub(crate) addr: SocketAddr,
    pub(crate) state: FakeGitHubState,
}

impl FakeGitHubServer {
    pub(crate) async fn start() -> Self {
        let state = FakeGitHubState::new();
        let router = build_router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve fake gh");
        });
        Self { addr, state }
    }

    pub(crate) fn source(&self) -> GitHubIssueSource {
        GitHubIssueSource::with_config(GitHubClientConfig {
            api_base_url: format!("http://{}", self.addr),
            attachment_base_url: Some(format!("http://{}/__attachments", self.addr)),
            public_ca_pem: None,
            connect_timeout_secs: 5,
            request_timeout_secs: 5,
        })
        .expect("build test GitHubIssueSource")
    }
}

fn build_router(state: FakeGitHubState) -> Router {
    Router::new()
        .route("/app-manifests/{code}/conversions", post(convert_manifest))
        .route("/app/installations", get(list_installations))
        .route("/app/installations/{id}", get(get_installation))
        .route(
            "/app/installations/{id}/access_tokens",
            post(create_installation_token),
        )
        .route("/installation/repositories", get(list_installation_repos))
        .route("/user", get(get_user))
        .route("/user/orgs", get(crate::discovery::memberships))
        .route("/user/repos", get(list_user_repos))
        .route(
            "/repos/{owner}/{repo}/issues",
            get(server_issues::list_issues),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}",
            get(server_issues::get_issue).patch(server_issues::patch_issue),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/comments",
            get(server_issues::list_comments).post(server_issues::create_comment),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/timeline",
            get(server_issues::list_timeline),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/sub_issues",
            get(server_issues::list_sub_issues),
        )
        .route(
            "/__attachments/{host}/{*path}",
            get(server_issues::serve_attachment),
        )
        .with_state(state)
}

pub(crate) fn require_api_headers(headers: &HeaderMap) -> Result<(), Response> {
    let ver = headers
        .get("x-github-api-version")
        .and_then(|v| v.to_str().ok());
    let accept = headers.get("accept").and_then(|v| v.to_str().ok());
    if ver != Some(GITHUB_API_VERSION) || accept != Some("application/vnd.github+json") {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "missing pinned GitHub API headers",
        ));
    }
    Ok(())
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

fn require_jwt_headers(headers: &HeaderMap) -> Result<(), Response> {
    require_api_headers(headers)?;
    if bearer_token(headers).is_none_or(|tok| tok.split('.').count() != 3) {
        return Err(json_error(StatusCode::UNAUTHORIZED, "JWT required"));
    }
    Ok(())
}

pub(crate) fn check_pat_or_app_token(headers: &HeaderMap) -> Result<&str, Response> {
    require_api_headers(headers)?;
    let Some(token) = bearer_token(headers) else {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "Requires authentication",
        ));
    };
    match token {
        PAT_VALID => Ok(token),
        t if t.starts_with(APP_TOKEN_PREFIX) => Ok(t),
        PAT_EXPIRED => Err(json_error(
            StatusCode::UNAUTHORIZED,
            "Bad credentials: token has expired",
        )),
        PAT_REJECTED => Err(json_error(StatusCode::UNAUTHORIZED, "Bad credentials")),
        PAT_APPROVAL_PENDING => Err(json_error(
            StatusCode::FORBIDDEN,
            "Personal access token pending organization administrator approval",
        )),
        PAT_MISSING_PERMS => Err(missing_perm_response()),
        _ => Err(json_error(StatusCode::UNAUTHORIZED, "Bad credentials")),
    }
}

pub(crate) fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "message": message }))).into_response()
}

fn missing_perm_response() -> Response {
    let mut resp = json_error(
        StatusCode::FORBIDDEN,
        "Resource not accessible by personal access token",
    );
    resp.headers_mut().insert(
        "x-accepted-github-permissions",
        HeaderValue::from_static("issues=write, metadata=read"),
    );
    resp
}

fn installation_json(id: u64, permissions: &BTreeMap<String, String>) -> Value {
    json!({
        "id": id,
        "app_slug": "checklist-app",
        "account": { "login": "acme", "type": "Organization" },
        "permissions": permissions
    })
}

async fn convert_manifest(headers: HeaderMap, Path(code): Path<String>) -> Response {
    if let Err(resp) = require_api_headers(&headers) {
        return resp;
    }
    if code != "valid-manifest-code" {
        return json_error(StatusCode::NOT_FOUND, "Manifest conversion code expired");
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": 778899,
            "slug": "checklist-app",
            "name": "Checklist",
            "pem": fixtures::test_pkcs1_pem(),
            "html_url": "https://github.com/apps/checklist-app"
        })),
    )
        .into_response()
}

async fn list_installations(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = require_jwt_headers(&headers) {
        return resp;
    }
    let guard = state.inner.lock().await;
    if !guard.installation_installed {
        return Json(json!([])).into_response();
    }
    let page = parse_usize(&params, "page", 1);
    let mut install = installation_json(4455, &guard.installation_permissions);
    if page == 1 {
        install["account"]["login"] = json!("elsewhere");
        install["id"] = json!(8877);
    }
    let mut response = Json(json!([install])).into_response();
    if page == 1 {
        add_next_link(&mut response, "/app/installations", 2, 1);
    }
    response
}

async fn get_installation(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(resp) = require_jwt_headers(&headers) {
        return resp;
    }
    let guard = state.inner.lock().await;
    if !guard.installation_installed || id != 4455 {
        return json_error(StatusCode::NOT_FOUND, "Installation not found");
    }
    Json(installation_json(id, &guard.installation_permissions)).into_response()
}

async fn create_installation_token(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(resp) = require_api_headers(&headers) {
        return resp;
    }
    let mut guard = state.inner.lock().await;
    if !guard.installation_installed || id != 4455 {
        return json_error(StatusCode::NOT_FOUND, "Installation not found");
    }
    guard.app_token_mints += 1;
    let token = format!("{APP_TOKEN_PREFIX}{}", guard.app_token_mints);
    (
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "expires_at": guard.app_token_expiry,
            "permissions": guard.installation_permissions
        })),
    )
        .into_response()
}

async fn get_user(headers: HeaderMap) -> Response {
    let token = match check_pat_or_app_token(&headers) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let mut resp = Json(json!({
        "login": "octocat",
        "name": "The Octocat",
        "type": "User"
    }))
    .into_response();
    if token == PAT_VALID {
        resp.headers_mut().insert(
            "github-authentication-token-expiration",
            HeaderValue::from_static("2027-06-01 00:00:00 UTC"),
        );
    }
    resp
}

async fn list_installation_repos(
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    paginate_repos("/installation/repositories", &params, true)
}

async fn list_user_repos(
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    paginate_repos("/user/repos", &params, false)
}

fn paginate_repos(path: &str, params: &BTreeMap<String, String>, wrapped: bool) -> Response {
    let per_page = parse_usize(params, "per_page", 100);
    let page = parse_usize(params, "page", 1).max(1);
    let mut repos = fixtures::repositories();
    if !wrapped && per_page == 2 {
        repos.push(json!({"id":8844,"full_name":"Solo/me"}));
    }
    let start = (page - 1).saturating_mul(per_page);
    let slice: Vec<Value> = repos.iter().skip(start).take(per_page).cloned().collect();
    let has_next = start + slice.len() < repos.len();
    let body = if wrapped {
        json!({ "total_count": repos.len(), "repositories": slice })
    } else {
        Value::Array(slice)
    };
    let mut resp = Json(body).into_response();
    if has_next {
        add_next_link(&mut resp, path, page + 1, per_page);
    }
    resp
}

pub(crate) fn parse_usize(params: &BTreeMap<String, String>, key: &str, default: usize) -> usize {
    params
        .get(key)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
}

pub(crate) fn add_next_link(resp: &mut Response, path: &str, next_page: usize, per_page: usize) {
    let link = format!(
        "<https://api.github.com{path}?per_page={per_page}&page={next_page}>; rel=\"next\""
    );
    resp.headers_mut()
        .insert("link", HeaderValue::from_str(&link).expect("link header"));
}
