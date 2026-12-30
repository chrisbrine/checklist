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
        let case = auth_case(path)?;
        let e = self.challenge.take().context("missing challenge")?;
        ensure!(
            *body == case.expected
                && e.method == case.method
                && e.project_id.as_deref() == case.project,
            "wrong grant body"
        );
        ensure!(
            e.payload_sha256 == Digest::command_payload(case.method, case.project, &case.signed)?,
            "wrong signed grant"
        );
        ensure!(
            headers["checklist-command-id"] == e.command_id.to_string()
                && headers["checklist-command-admission"] == "smoke-admission",
            "wrong admission"
        );
        self.verify(&e, headers["checklist-signature"].to_str()?)?;
        Ok(json!({"command_id":self.admission,"command_outcome":"succeeded","data":case.data}))
    }
}

const COMPUTER_ID: &str = "22222222-2222-4222-8222-222222222222";
const WORKSPACE_PROJECT: &str = "33333333-3333-4333-8333-333333333333";

struct AuthCase {
    method: &'static str,
    project: Option<&'static str>,
    signed: Value,
    expected: Value,
    data: Value,
}

fn fp() -> String {
    "a".repeat(64)
}

fn auth_case(path: &str) -> Result<AuthCase> {
    let rename = format!("/v1/auth/computers/{COMPUTER_ID}/rename");
    let root = format!("container-folder:{}", "b".repeat(64));
    let workspace = format!("/v1/auth/container-workspaces/{root}/revoke");
    if path == rename {
        return Ok(AuthCase {
            method: "POST /v1/auth/computers/{computer_id}/rename",
            project: None,
            signed: json!({"computer_id":COMPUTER_ID,"name":"Mac Studio"}),
            expected: json!({"name":"Mac Studio"}),
            data: json!({"host":{"computer_id":COMPUTER_ID,"name":"Mac Studio","platform":"macos"}}),
        });
    }
    if path == workspace {
        return Ok(AuthCase {
            method: "POST /v1/auth/container-workspaces/{id}/revoke",
            project: Some(WORKSPACE_PROJECT),
            signed: json!({"project_id":WORKSPACE_PROJECT,"root_ref":root}),
            expected: json!({"project_id":WORKSPACE_PROJECT}),
            data: json!({"project_id":WORKSPACE_PROJECT,"root_ref":root,"revoked_grants":1}),
        });
    }
    match path {
        "/v1/auth/issuers/box/grants" => Ok(AuthCase {
            method: "POST /v1/auth/issuers/{issuer_id}/grants",
            project: None,
            signed: json!({"issuer_id":"box","capabilities":["full"],"all_projects":true}),
            expected: json!({"capabilities":["full"],"all_projects":true}),
            data: json!({"issuer_id":"box"}),
        }),
        "/v1/auth/issuers/box/revoke" => Ok(AuthCase {
            method: "POST /v1/auth/issuers/{id}/revoke",
            project: None,
            signed: json!({"issuer_id":"box"}),
            expected: json!({}),
            data: json!({"issuer_id":"box"}),
        }),
        "/v1/auth/project-grants/desktop-smoke/box/revoke" => Ok(AuthCase {
            method: "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
            project: Some(PROJECT),
            signed: json!({"issuer_id":"box","project_id":PROJECT}),
            expected: json!({}),
            data: json!({"issuer_id":"box","project_id":PROJECT}),
        }),
        "/v1/auth/issuers/box/host" => host_case(),
        "/v1/auth/owner/enrollments"
        | "/v1/auth/issuers/owner-2/key-approvals"
        | "/v1/auth/machines/enrollments" => enrollment_case(path),
        _ => anyhow::bail!("wrong grant path"),
    }
}

fn host_case() -> Result<AuthCase> {
    let host = json!({"computer_id":COMPUTER_ID,"name":"Mac Studio","platform":"macos"});
    Ok(AuthCase {
        method: "POST /v1/auth/issuers/{issuer_id}/host",
        project: None,
        signed: json!({"issuer_id":"box","host":host}),
        expected: json!({"host":host}),
        data: json!({"issuer_id":"box","host":host}),
    })
}

fn enrollment_case(path: &str) -> Result<AuthCase> {
    match path {
        "/v1/auth/owner/enrollments" => {
            let target =
                json!({"issuer_id":"owner-2","fingerprint":fp(),"purpose":"owner_signing"});
            Ok(AuthCase {
                method: "POST /v1/auth/owner/enrollments",
                project: None,
                signed: json!({"purpose":"additional_owner","target":target,"machine":null}),
                expected: json!({"purpose":"additional_owner","target":target}),
                data: json!({"approval_id":"55555555-5555-4555-8555-555555555555"}),
            })
        }
        "/v1/auth/issuers/owner-2/key-approvals" => {
            let target = json!({"issuer_id":"owner-2","fingerprint":fp(),"purpose":"owner_signing","generation":"2"});
            Ok(AuthCase {
                method: "POST /v1/auth/issuers/{id}/key-approvals",
                project: None,
                signed: json!({"purpose":"owner_key_rotation","target":target,"machine":null}),
                expected: json!({"purpose":"owner_key_rotation","target":target}),
                data: json!({"approval_id":"66666666-6666-4666-8666-666666666666"}),
            })
        }
        "/v1/auth/machines/enrollments" => machine_case(),
        _ => anyhow::bail!("wrong enrollment path"),
    }
}

fn machine_case() -> Result<AuthCase> {
    let target = json!({"issuer_id":"mach-1","fingerprint":fp(),"purpose":"machine_attestation"});
    let ws = |caps: Value| {
        json!([{
            "id":"ws-1","project_id":WORKSPACE_PROJECT,"root_ref":"repo","root_fingerprint":fp(),
            "binding_scope":"codex_cli","permission":"write","capabilities":caps
        }])
    };
    Ok(AuthCase {
        method: "POST /v1/auth/machines/enrollments",
        project: None,
        signed: json!({
            "purpose":"machine_enroll",
            "target":target,
            "machine":{"providers":["codex","gemini"],"workspaces":ws(json!(["task_create","task_edit"]))}
        }),
        expected: json!({
            "purpose":"machine_enroll",
            "target":target,
            "machine":{
                "providers":["gemini","codex"],
                "workspaces":ws(json!(["task_edit","task_create"])),
                "host":null,
                "all_projects":false
            }
        }),
        data: json!({"approval_id":"77777777-7777-4777-8777-777777777777"}),
    })
}
