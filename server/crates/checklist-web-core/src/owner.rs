use checklist_domain::{
    browser_write::{CommandReceipt, ProofKind, is_owner_challenge_method},
    json_input,
};
use serde::Deserialize;

const INVALID: &str = "Invalid or out-of-scope Checklist owner receipt";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    #[serde(default)]
    project_id: Option<String>,
    method: String,
    command_id: Option<String>,
    #[serde(default = "browser_proof")]
    proof_kind: ProofKind,
}

fn browser_proof() -> ProofKind {
    ProofKind::BrowserAutheliaSession
}

pub(super) fn decode(body: &str, scope: &str) -> Result<String, &'static str> {
    if body.len() > 2 * 1024 * 1024 || scope.len() > 4096 {
        return Err(INVALID);
    }
    let scope: Scope = json_input::decode_unique(scope.as_bytes()).map_err(|_| INVALID)?;
    if !is_owner_challenge_method(&scope.method) {
        return Err(INVALID);
    }
    let result: CommandReceipt = json_input::decode_unique(body.as_bytes()).map_err(|_| INVALID)?;
    if !result.matches_method_with_proof(
        scope.project_id.as_deref(),
        &scope.method,
        scope.proof_kind,
    ) || scope.command_id.is_some_and(|id| id != result.command_id)
    {
        return Err(INVALID);
    }
    serde_json::to_string(&result).map_err(|_| INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn desktop_proof_requires_explicit_policy_and_never_accepts_browser_receipts() {
        let id = "11000000-0000-4000-8000-000000000001";
        let mut scope = json!({"method":"task_create","project_id":"p","command_id":id});
        let mut body = json!({"command_id":id,"status":"succeeded","proof_kind":"owner_device",
            "result":{"project_id":"p","id":"t1"}});
        let receipt: CommandReceipt = serde_json::from_value(body.clone()).unwrap();
        assert!(!receipt.matches_method(Some("p"), "task_create"));
        assert!(decode(&body.to_string(), &scope.to_string()).is_err());
        scope["proof_kind"] = json!("owner_device");
        assert!(decode(&body.to_string(), &scope.to_string()).is_ok());
        body["proof_kind"] = json!("browser_authelia_session");
        assert!(decode(&body.to_string(), &scope.to_string()).is_err());
    }

    #[test]
    fn receipt_checks_exact_scope_and_rejects_private_fields() {
        let id = "11000000-0000-4000-8000-000000000001";
        let scope = json!({"method":"human_request_cancel","project_id":"p","command_id":id});
        let mut body = json!({
            "command_id":id,"status":"succeeded","proof_kind":"browser_authelia_session",
            "result":{"request_id":"r","project_id":"p","state":"canceled","revision":"2","owner_snoozed":false}
        });
        assert!(decode(&body.to_string(), &scope.to_string()).is_ok());
        body["result"]["project_id"] = json!("another");
        assert!(decode(&body.to_string(), &scope.to_string()).is_err());
        body["result"]["project_id"] = json!("p");
        body["result"]["signed_envelope"] = json!("private");
        assert!(decode(&body.to_string(), &scope.to_string()).is_err());

        let create_scope = json!({"method":"task_create","project_id":"p","command_id":id});
        let create_body = json!({
            "command_id":id,"status":"succeeded","proof_kind":"browser_authelia_session",
            "result":{"id":"t1","project_id":"p","key":"CL-1","title":"Created"}
        });
        assert!(decode(&create_body.to_string(), &create_scope.to_string()).is_ok());
        let install_scope = json!({"method":"project_create","command_id":id});
        let install_body = json!({
            "command_id":id,"status":"succeeded","proof_kind":"browser_authelia_session",
            "result":{"id":"proj-new","name":"New"}
        });
        assert!(decode(&install_body.to_string(), &install_scope.to_string()).is_ok());
        let denied = json!({"method":"codex_thread_start","project_id":"p","command_id":id});
        assert!(decode(&create_body.to_string(), &denied.to_string()).is_err());

        for (method, project_id, result) in [
            (
                "POST /v1/auth/machines/enrollments",
                None,
                json!({"approval_id": id, "code": "abc"}),
            ),
            (
                "POST /v1/auth/issuers/{id}/revoke",
                None,
                json!({"issuer_id": "dev-1"}),
            ),
            (
                "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
                Some("p"),
                json!({"project_id": "p", "issuer_id": "dev-1"}),
            ),
        ] {
            let auth_scope = json!({"method": method, "project_id": project_id, "command_id": id});
            let auth_body = json!({
                "command_id": id, "status": "succeeded",
                "proof_kind": "browser_authelia_session", "result": result
            });
            assert!(
                decode(&auth_body.to_string(), &auth_scope.to_string()).is_ok(),
                "{method}"
            );
        }
    }
}
