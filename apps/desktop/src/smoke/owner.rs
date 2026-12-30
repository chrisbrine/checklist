use super::*;

impl Mock {
    pub(super) fn host_path(path: &str) -> bool {
        path.starts_with("/v1/commands/") || path.starts_with("/v1/auth/")
    }

    pub(super) fn host_request(
        &mut self,
        path: &str,
        headers: hyper::HeaderMap,
        body: &Value,
    ) -> Result<Value> {
        match path.strip_prefix("/v1/commands/") {
            Some("attachment_reference_save") => self.reference(headers, body),
            Some(method) => self.work(method, headers, body),
            None => self.grant(path, headers, body),
        }
    }

    fn work(&mut self, method: &str, headers: hyper::HeaderMap, body: &Value) -> Result<Value> {
        let mut receipt = self.write(headers, body, method)?;
        let first = Digest::hash(b"fixture first").to_string();
        let second = Digest::hash(b"fixture rotated").to_string();
        let mut result = json!({"id":"attempt","task_id":"ticket","project_id":PROJECT,"state":"active","revision":5});
        match method {
            "work_claim" => {
                ensure!(body.get("claim_token").is_none(), "claim must be public");
                result["claim_token"] = json!(first);
            }
            "work_claim_recover" => {
                ensure!(
                    body.get("claim_token").is_none()
                        && body["original_command_id"] == self.admission.to_string(),
                    "invalid recovery"
                );
                result["claim_token"] = json!(second);
            }
            "work_checkpoint" | "policy_acknowledge" | "work_submit" => {
                ensure!(
                    body["claim_token"] == first && body["attempt_id"] == "attempt",
                    "missing first claim"
                );
                if method == "work_submit" {
                    result["state"] = json!("submitted");
                }
            }
            "work_release" => {
                ensure!(
                    body["claim_token"] == second && body["attempt_id"] == "attempt",
                    "required rotation"
                );
                result["state"] = json!("released");
            }
            _ => anyhow::bail!("invalid fixture method"),
        }
        receipt["data"] = result;
        Ok(receipt)
    }

    fn grant(&mut self, path: &str, headers: hyper::HeaderMap, body: &Value) -> Result<Value> {
        let (method, project, args, expected) = match path {
            "/v1/auth/issuers/box/grants" => (
                "POST /v1/auth/issuers/{issuer_id}/grants",
                None,
                json!({"issuer_id":"box","capabilities":["full"],"all_projects":true}),
                json!({"capabilities":["full"],"all_projects":true}),
            ),
            "/v1/auth/issuers/box/revoke" => (
                "POST /v1/auth/issuers/{id}/revoke",
                None,
                json!({"issuer_id":"box"}),
                json!({}),
            ),
            "/v1/auth/project-grants/desktop-smoke/box/revoke" => (
                "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
                Some(PROJECT),
                json!({"issuer_id":"box","project_id":PROJECT}),
                json!({}),
            ),
            _ => anyhow::bail!("wrong grant path"),
        };
        let e = self.challenge.take().context("missing challenge")?;
        ensure!(
            *body == expected && e.method == method && e.project_id.as_deref() == project,
            "wrong grant body"
        );
        ensure!(
            e.payload_sha256 == Digest::command_payload(method, project, &args)?,
            "wrong signed grant"
        );
        ensure!(
            headers["checklist-command-id"] == e.command_id.to_string()
                && headers["checklist-command-admission"] == "smoke-admission",
            "wrong admission"
        );
        self.verify(&e, headers["checklist-signature"].to_str()?)?;
        Ok(
            json!({"command_id":self.admission,"command_outcome":"succeeded","data":{"issuer_id":"box"}}),
        )
    }
}
