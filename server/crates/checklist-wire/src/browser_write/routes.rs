//! Shared route and method classification for authenticated owner Web access (CL-1034).

use crate::browser_selector;

pub const CHALLENGE_PATH: &str = "/v1/auth/browser/owner/challenge";
pub const PROOF_PURPOSE: &str = "browser_session_owner";
pub const COMMAND_PREFIX: &str = "/v1/commands/";
const QUERY_PREFIX: &str = "/v1/queries/";
pub const ALL_WRITABLE_ACTION: &str = "*";
const DEFAULT_COMMAND_BODY_LIMIT: usize = 256 * 1024;
pub const LARGE_COMMAND_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// Commands that stay restricted to native host/agent brokers or internal media
/// gateway hops and never run directly from browser JS.
const DENIED_BROWSER_COMMANDS: &[&str] = &[
    "agent_message_send",
    "attachment_read",
    "codex_thread_start",
    "media_original_read",
    "session_attach_task",
    "source_capture_register",
    "t3_thread_start",
    "task_handoff_prepare",
];

/// Large-payload owner commands admitted up to 2 MiB JSON bodies.
const LARGE_BODY_COMMANDS: &[&str] = &[
    "attachment_add",
    "attachment_update",
    "import_commit",
    "import_preview",
    "media_intake_capture",
    "media_intake_revise",
    "media_round_create",
    "media_type_create",
    "media_type_revise",
    "message_send",
    "policy_apply",
    "policy_propose",
    "project_edit",
    "project_icon_import",
    "task_bulk_edit",
    "task_create",
    "task_edit",
];

/// Signed HTTP write methods outside `/v1/commands/<method>` admitted for owner Web.
const OWNER_HTTP_WRITE_METHODS: &[&str] = &[
    "upload_reserve",
    "upload_commit",
    "integration_credential_stage",
    "integration_app_flow_start",
    "POST /v1/auth/owner/enrollments",
    "POST /v1/auth/machines/enrollments",
    "POST /v1/auth/issuers/{id}/revoke",
    "POST /v1/auth/issuers/{id}/key-approvals",
    "POST /v1/auth/issuers/{issuer_id}/host",
    "POST /v1/auth/issuers/{issuer_id}/grants",
    "POST /v1/auth/computers/{computer_id}/rename",
    "POST /v1/auth/container-workspaces/{id}/revoke",
    "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
];

fn snake_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
}

fn segment(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value.contains('/')
        && !value.contains('\\')
        && !matches!(value, "." | "..")
        && value.bytes().all(|b| b.is_ascii_graphic() && b != b'?')
}

/// Validate one owner command method name (ASCII lowercase identifier, not host-only).
pub fn is_owner_command_method(name: &str) -> bool {
    snake_name(name) && !DENIED_BROWSER_COMMANDS.contains(&name)
}

/// Validate any method accepted by `/v1/auth/browser/owner/challenge`.
pub fn is_owner_challenge_method(name: &str) -> bool {
    is_owner_command_method(name) || OWNER_HTTP_WRITE_METHODS.contains(&name)
}

/// Extract an owner command method from `/v1/commands/<method>`.
pub fn command_method(path: &str) -> Option<&str> {
    path.strip_prefix(COMMAND_PREFIX)
        .filter(|name| is_owner_command_method(name))
}

/// Maximum accepted JSON body size for one owner command on the browser edge.
pub fn command_body_limit(method: &str) -> usize {
    if LARGE_BODY_COMMANDS.contains(&method) {
        LARGE_COMMAND_BODY_LIMIT
    } else {
        DEFAULT_COMMAND_BODY_LIMIT
    }
}

/// Validate one entry in `writable_actions` (`"*"` or a valid command method name).
pub fn is_writable_action_token(token: &str) -> bool {
    token == ALL_WRITABLE_ACTION || is_owner_command_method(token)
}

/// True for authenticated owner GET routes beyond the core browser projection reads.
pub fn is_owner_read_path(path: &str) -> bool {
    if matches!(path, "/v1/service" | "/v1/owner/workspace" | "/v1/orchestrator") {
        return true;
    }
    if let Some(name) = path.strip_prefix(QUERY_PREFIX) {
        return snake_name(name);
    }
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["", "v1", "commands" | "operations" | "backups", id] => segment(id),
        ["", "v1", "operations", id, "wait"] => segment(id),
        ["", "v1", "projects", project, "settings"] => segment(project),
        _ => false,
    }
}

/// Challenge method name and optional project scope for an owner POST route outside `/v1/commands/*`.
pub fn owner_http_write_method(path: &str) -> Option<(&'static str, Option<&str>)> {
    match path {
        "/v1/integrations/credentials/stage" => return Some(("integration_credential_stage", None)),
        "/v1/integrations/app-flow/start" => return Some(("integration_app_flow_start", None)),
        "/v1/auth/owner/enrollments" => return Some(("POST /v1/auth/owner/enrollments", None)),
        "/v1/auth/machines/enrollments" => return Some(("POST /v1/auth/machines/enrollments", None)),
        _ => {}
    }
    let parts: Vec<_> = path.split('/').collect();
    project_http_write(&parts).or_else(|| auth_http_write(&parts))
}

fn project_http_write<'a>(parts: &[&'a str]) -> Option<(&'static str, Option<&'a str>)> {
    match parts {
        ["", "v1", "projects", p, "uploads"] if segment(p) => Some(("upload_reserve", Some(p))),
        ["", "v1", "projects", p, "uploads", u, action] if segment(p) && segment(u) => {
            match *action {
                "commit" => Some(("upload_commit", Some(p))),
                "reissue" => Some(("upload_reissue", Some(p))),
                _ => None,
            }
        }
        _ => None,
    }
}

fn auth_http_write<'a>(parts: &[&'a str]) -> Option<(&'static str, Option<&'a str>)> {
    match parts {
        ["", "v1", "auth", "issuers", id, action] if segment(id) => issuer_http_write(action),
        ["", "v1", "auth", "computers", id, "rename"] if segment(id) => {
            Some(("POST /v1/auth/computers/{computer_id}/rename", None))
        }
        ["", "v1", "auth", "container-workspaces", id, "revoke"] if segment(id) => {
            Some(("POST /v1/auth/container-workspaces/{id}/revoke", None))
        }
        ["", "v1", "auth", "project-grants", p, id, "revoke"] if segment(p) && segment(id) => {
            Some(("POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke", Some(p)))
        }
        _ => None,
    }
}

fn issuer_http_write<'a>(action: &str) -> Option<(&'static str, Option<&'a str>)> {
    let method = match action {
        "revoke" => "POST /v1/auth/issuers/{id}/revoke",
        "key-approvals" => "POST /v1/auth/issuers/{id}/key-approvals",
        "host" => "POST /v1/auth/issuers/{issuer_id}/host",
        "grants" => "POST /v1/auth/issuers/{issuer_id}/grants",
        _ => return None,
    };
    Some((method, None))
}

/// Canonical fallback wire error code for non-2xx owner HTTP replies without a JSON code.
pub fn fallback_owner_error_code(status: u16) -> &'static str {
    match status {
        400 | 422 => "INVALID_INPUT",
        401 => "UNAUTHENTICATED",
        403 => "FORBIDDEN",
        404 => "NOT_FOUND",
        409 => "CONFLICT",
        410 => "OBJECT_UNAVAILABLE",
        412 => "REVISION_CONFLICT",
        413 => "RESULT_TOO_LARGE",
        429 => "RATE_LIMITED",
        _ => "STORE_UNAVAILABLE",
    }
}

/// Extract `(project_selector, upload_id)` from `PUT /v1/web/projects/<selector>/uploads/<uuid>`.
pub fn browser_upload_put(path: &str) -> Option<(&str, &str)> {
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["", "v1", "web", "projects", selector, "uploads", upload_id]
            if browser_selector::valid(selector) && super::canonical_command_id(upload_id) =>
        {
            Some((selector, upload_id))
        }
        _ => None,
    }
}
