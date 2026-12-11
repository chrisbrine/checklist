use checklist_domain::{
    browser_write::{BrowserAction, CommandReceipt},
    json_input,
};
use serde::Deserialize;

const INVALID: &str = "Invalid or out-of-scope Checklist owner receipt";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    project_id: String,
    method: BrowserAction,
    command_id: Option<String>,
}

pub(super) fn decode(body: &str, scope: &str) -> Result<String, &'static str> {
    if body.len() > 256 * 1024 || scope.len() > 4096 {
        return Err(INVALID);
    }
    let scope: Scope = json_input::decode_unique(scope.as_bytes()).map_err(|_| INVALID)?;
    let result: CommandReceipt = json_input::decode_unique(body.as_bytes()).map_err(|_| INVALID)?;
    if !result.matches(&scope.project_id, scope.method)
        || scope.command_id.is_some_and(|id| id != result.command_id)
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
    }
}
