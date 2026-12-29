use super::*;
use crate::admission;
use axum::http::{HeaderMap, Method, Uri, header};
use checklist_domain::{
    browser_selector,
    browser_write::{is_owner_read_path, owner_http_write_method},
};

fn intent(path: &str, method: &str, proj: Option<&str>, args: Value) -> (Option<String>, Value) {
    let input = WriteInput { project_id: proj.map(str::to_owned), args, command_id: None };
    let (wi, _) = challenge_request(path, method, proj, &input).unwrap();
    (wi.project_id, wi.args)
}

#[test]
fn canonical_write_intent_matches_upload_and_auth_admin_routes() {
    let uid = "11111111-1111-4111-8111-111111111111";
    let cid = "22222222-2222-4222-8222-222222222222";
    let pid = "33333333-3333-4333-8333-333333333333";
    let cases = [
        (format!("/v1/projects/p1_70/uploads/{uid}/commit"), "upload_commit", Some("p"), json!({}), Some("p"), json!({"upload_id": uid})),
        ("/v1/auth/issuers/dev-1/revoke".into(), "POST /v1/auth/issuers/{id}/revoke", None, json!({}), None, json!({"issuer_id": "dev-1"})),
        ("/v1/auth/project-grants/p1_70/dev-1/revoke".into(), "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke", Some("p"), json!({}), Some("p"), json!({"project_id": "p", "issuer_id": "dev-1"})),
        (format!("/v1/auth/computers/{cid}/rename"), "POST /v1/auth/computers/{computer_id}/rename", None, json!({"name": "Mac Studio"}), None, json!({"computer_id": cid, "name": "Mac Studio"})),
        ("/v1/auth/issuers/mach-1/grants".into(), "POST /v1/auth/issuers/{issuer_id}/grants", None, json!({"capabilities": ["task_edit", "task_create"], "all_projects": true}), None, json!({"issuer_id": "mach-1", "capabilities": ["task_create", "task_edit"], "all_projects": true})),
        ("/v1/auth/container-workspaces/root-1/revoke".into(), "POST /v1/auth/container-workspaces/{id}/revoke", None, json!({"project_id": pid}), Some(pid), json!({"project_id": pid, "root_ref": "root-1"})),
    ];
    for (path, method, proj, body, exp_proj, exp_args) in cases {
        let (got_proj, got_args) = intent(&path, method, proj, body);
        assert_eq!(got_proj.as_deref(), exp_proj, "{method}");
        assert_eq!(got_args, exp_args, "{method}");
    }
    let enroll = json!({"purpose": "additional_owner", "target": {"issuer_id": "owner-2", "fingerprint": "a".repeat(64), "purpose": "owner_signing"}});
    let (ep, ea) = intent("/v1/auth/owner/enrollments", "POST /v1/auth/owner/enrollments", None, enroll);
    assert_eq!(ep, None);
    assert!(ea.get("machine").is_some_and(Value::is_null));
}

#[test]
fn long_512_byte_project_selector_accepted_across_owner_routes() {
    let selector = browser_selector::encode(&"p".repeat(512)).unwrap();
    assert_eq!(selector.len(), 1027);
    assert!(is_owner_read_path(&format!("/v1/projects/{selector}/settings")));
    assert_eq!(
        owner_http_write_method(&format!("/v1/projects/{selector}/uploads")),
        Some(("upload_reserve", Some(selector.as_str())))
    );
    assert_eq!(
        owner_http_write_method(&format!("/v1/auth/project-grants/{selector}/dev-1/revoke")),
        Some(("POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke", Some(selector.as_str())))
    );
}

#[test]
fn owner_read_query_decodes_form_encoding_once_without_double_encoding() {
    let uri: Uri = "/v1/queries/integration_providers?q=hello+world%2B1&path=a%2Fb&label=%C3%A9".parse().unwrap();
    let mut cfg = crate::config::Config::fixture("127.0.0.1:9".parse().unwrap());
    cfg.allow_owner_writes = true;
    let mut headers = HeaderMap::new();
    for (k, v) in [
        ("x-checklist-verified-user", "fixture"), ("x-checklist-verified-origin", "https://fixture.test"),
        ("sec-fetch-site", "same-origin"), ("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty"),
    ] {
        headers.insert(k, v.parse().unwrap());
    }
    headers.insert(header::COOKIE, format!("__Host-checklist-session={}", "A".repeat(43)).parse().unwrap());
    let req = admission::read(&Method::GET, &uri, &headers, &cfg).unwrap();
    assert!(matches!(req.route, admission::Route::OwnerRead));
    assert_eq!(req.query, vec![("q".into(), "hello world+1".into()), ("path".into(), "a/b".into()), ("label".into(), "é".into())]);
    let bad: Uri = "/v1/queries/integration_providers?q=%ZZ".parse().unwrap();
    assert_eq!(admission::read(&Method::GET, &bad, &headers, &cfg).err(), Some(StatusCode::BAD_REQUEST));
}
