use super::{
    Assembly,
    http::{Admission, json_response, response_bytes, response_json, send, sign},
    operation_wait,
};
use crate::identity::command_digest;
use checklist_domain::identity::Envelope;
use checklist_store_identity::Credentials;
use reqwest::{Method, RequestBuilder, Response, StatusCode, header};
use serde_json::{Value, json};
use uuid::Uuid;

impl Assembly {
    pub async fn mint(&self, caller: &Credentials) -> Admission {
        let (headers, data) = json_response(
            self.request(Method::POST, "/v1/command-admissions")
                .bearer_auth(&caller.access_token),
            StatusCode::OK,
        )
        .await;
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let id = Uuid::parse_str(data["command_id"].as_str().expect("minted command ID"))
            .expect("canonical command UUID");
        assert_eq!(id.get_version_num(), 4);
        let proof = data["command_admission"].as_str().expect("admission proof");
        assert!(!proof.is_empty() && proof.len() <= 512);
        Admission {
            id,
            proof: proof.to_owned(),
        }
    }

    pub async fn terminal(
        &self,
        caller: &Credentials,
        project: Option<&str>,
        reply: Response,
    ) -> (StatusCode, Value) {
        let status = reply.status();
        let (_, body) = response_json(reply, status).await;
        if status != StatusCode::ACCEPTED {
            return (status, body);
        }
        let terminal = self.wait_for_terminal(caller, project, &body).await;
        let status = match terminal["error"] {
            Value::Null => StatusCode::OK,
            _ => StatusCode::CONFLICT,
        };
        (status, terminal)
    }

    pub async fn wait_operation(
        &self,
        caller: &Credentials,
        operation: &str,
        project: Option<&str>,
        seconds: &str,
    ) -> (StatusCode, Value) {
        let mut query = vec![("wait_seconds", seconds)];
        query.extend(project.map(|id| ("project_id", id)));
        let response = self
            .get_query(&format!("/v1/operations/{operation}/wait"), caller, &query)
            .send()
            .await
            .unwrap_or_else(|_| operation_wait::no_error_code());
        let status = response.status();
        let body = serde_json::from_slice(&response_bytes(response).await)
            .unwrap_or_else(|_| operation_wait::no_error_code());
        (status, body)
    }

    pub async fn owner_headers(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        admission: &Admission,
    ) -> Envelope {
        self.owner_headers_for_id(method, project, args, admission.id)
            .await
    }

    pub async fn owner_headers_for_id(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        id: Uuid,
    ) -> Envelope {
        let (_, reply) = json_response(
            self.request(Method::POST, "/v1/auth/owner/challenges")
                .bearer_auth(&self.db.owner.access_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(
                    json!({
                        "method": method, "project_id": project, "command_id": id,
                        "payload_sha256": command_digest(method, project, args),
                    })
                    .to_string(),
                ),
            StatusCode::OK,
        )
        .await;
        serde_json::from_value(reply["data"].clone()).expect("exact owner challenge")
    }

    pub async fn owner_command(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Response {
        let admission = self.mint(&self.db.owner).await;
        let proof = self.owner_headers(method, project, args, &admission).await;
        send(sign(
            self.command(method, project, args, &self.db.owner, &admission),
            &self.db.owner,
            &proof,
            &self.db.owner_key,
        ))
        .await
    }

    pub fn command(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        caller: &Credentials,
        admission: &Admission,
    ) -> RequestBuilder {
        self.command_with_proof(
            method,
            project,
            args,
            caller,
            (admission.id, Some(&admission.proof)),
        )
    }

    pub fn command_with_proof(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        caller: &Credentials,
        admission: (Uuid, Option<&str>),
    ) -> RequestBuilder {
        let (id, proof) = admission;
        let mut body = args.clone();
        assert!(body.is_object());
        let validator = body.as_object_mut().unwrap().remove("if_match");
        body["command_id"] = json!(id);
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        let request = self
            .request(Method::POST, &format!("/v1/commands/{method}"))
            .bearer_auth(&caller.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        let request = if let Some(proof) = proof {
            request.header("Checklist-Command-Admission", proof)
        } else {
            request
        };
        if let Some(tag) = validator {
            request.header(header::IF_MATCH, tag.as_str().expect("validator string"))
        } else {
            request
        }
    }
}
