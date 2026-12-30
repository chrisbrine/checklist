mod commands;
mod http;
mod launch;
mod launch_setup;
pub mod operation_wait;
pub mod transfer_profile;

pub use self::http::{
    Admission, binding, json_response, response_bytes, response_json, send, sign,
};

use self::http::{EdgeTask, ServerProcess};
use crate::identity::{Fixture, Key, machine_approval};
use checklist_client::{commands as client_commands, transport::Trust};
use checklist_domain::identity::{Audience, BrokerBinding, Envelope, MachineApproval, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};
use uuid::Uuid;

/// Launch the shipping executable in a separate, disposable database. Test
/// enrollment uses the same verifier as the identity component fixture.
pub struct Assembly {
    pub db: Fixture,
    pub directory: PathBuf,
    pub origin: String,
    pub transfer_origin: String,
    client: Client,
    ca: String,
    server_command: Command,
    operator_origin: String,
    child: ServerProcess,
    _edge: EdgeTask,
}

impl Assembly {
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        assert!(path.starts_with('/') && !path.starts_with("//"));
        self.client
            .request(method, format!("{}{path}", self.origin))
    }

    pub fn get(&self, path: &str, caller: &Credentials) -> RequestBuilder {
        self.request(Method::GET, path)
            .bearer_auth(&caller.access_token)
    }

    pub fn get_query<K: AsRef<str>, V: AsRef<str>>(
        &self,
        path: &str,
        caller: &Credentials,
        fields: &[(K, V)],
    ) -> RequestBuilder {
        assert!(path.starts_with('/') && !path.starts_with("//"));
        let mut url = Url::parse(&format!("{}{path}", self.origin)).expect("fixture URL");
        if !fields.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(fields.iter().map(|(k, v)| (k.as_ref(), v.as_ref())));
        }
        self.client.get(url).bearer_auth(&caller.access_token)
    }

    pub fn transfer(&self, method: Method, grant: &Value) -> RequestBuilder {
        let url =
            Url::parse(grant["url"].as_str().expect("transfer URL")).expect("valid transfer URL");
        assert!(
            url.origin().ascii_serialization() == self.transfer_origin,
            "transfer capability must target the disposable edge origin"
        );
        let mut request = self.client.request(method, url);
        for (name, value) in grant["headers"].as_object().expect("transfer headers") {
            request = request.header(
                name.as_str(),
                value.as_str().expect("ASCII transfer header"),
            );
        }
        request
    }

    pub fn ca_pem(&self) -> &[u8] {
        self.ca.as_bytes()
    }

    pub fn command_client(&self) -> client_commands::Server {
        client_commands::Server::new(&self.origin, Trust::PemRoots(self.ca.as_bytes()))
            .expect("assembled HTTPS with explicit trust")
    }

    pub fn session(&self, caller: &Credentials) -> client_commands::Session {
        self.command_client()
            .session(&self.origin, &caller.access_token)
            .expect("origin-bound client session")
    }

    pub async fn machine(&self, capabilities: &[&str]) -> (Key, Credentials) {
        self.approve_machine("3i-machine", None, capabilities).await
    }

    pub async fn approve_machine(
        &self,
        key_id: &str,
        project: Option<&str>,
        capabilities: &[&str],
    ) -> (Key, Credentials) {
        self.approve_machine_with_scope(key_id, project, capabilities, None)
            .await
    }

    pub async fn approve_machine_with_scope(
        &self,
        key_id: &str,
        project: Option<&str>,
        capabilities: &[&str],
        binding_scope: Option<&str>,
    ) -> (Key, Credentials) {
        let mut machine = machine_approval(Permission::Write);
        if let Some(project) = project {
            let workspace = &mut machine.workspaces[0];
            workspace.project_id = project.to_owned();
            workspace.id = format!("workspace-{project}");
        }
        machine.workspaces[0].capabilities = capabilities.iter().map(|cap| (*cap).into()).collect();
        if let Some(scope) = binding_scope {
            machine.workspaces[0].binding_scope = scope.to_owned();
        }
        self.pair_machine_with_approval(key_id, machine).await
    }

    pub async fn pair_machine_with_approval(
        &self,
        key_id: &str,
        machine: MachineApproval,
    ) -> (Key, Credentials) {
        let key = Key::new();
        let credentials = self.db.enroll_approved_machine(key_id, &key, machine).await;
        (key, credentials)
    }

    pub async fn enroll(
        &self,
        machine: &Credentials,
        key: &Key,
        binding: &BrokerBinding,
    ) -> Credentials {
        let (_, challenge) = json_response(
            self.request(Method::POST, "/v1/auth/agents/challenge")
                .bearer_auth(&machine.access_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_string(binding).unwrap()),
            StatusCode::OK,
        )
        .await;
        let mut envelope: Envelope =
            serde_json::from_value(challenge["data"].clone()).expect("broker challenge envelope");
        envelope.command_id = Uuid::new_v4();
        let (_, result) = json_response(
            self.agent_finish(machine, key, binding, &envelope),
            StatusCode::OK,
        )
        .await;
        let data = &result["data"];
        let field = |name: &str| {
            data[name]
                .as_str()
                .expect("agent credential field")
                .to_owned()
        };
        assert_eq!(data["audience"], "agent");
        Credentials {
            issuer_id: field("issuer_id"),
            issuer_generation: field("issuer_generation"),
            audience: Audience::Agent,
            access_token: field("access_token"),
            refresh_token: field("refresh_token"),
            expires_in: u16::try_from(data["expires_in"].as_u64().expect("agent token expiry"))
                .unwrap(),
        }
    }

    pub fn agent_finish(
        &self,
        machine: &Credentials,
        key: &Key,
        binding: &BrokerBinding,
        envelope: &Envelope,
    ) -> RequestBuilder {
        self.request(Method::POST, "/v1/auth/agents/enroll")
            .bearer_auth(&machine.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({
                    "challenge_id":envelope.challenge_id, "command_id":envelope.command_id,
                    "binding":binding, "signature":key.wire_signature(envelope),
                })
                .to_string(),
            )
    }

    pub async fn revoke(&self, caller: &Credentials, project: Option<&str>) {
        let (template, path, args) = match project {
            Some(project) => (
                "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
                format!("/v1/auth/project-grants/{project}/{}", caller.issuer_id) + "/revoke",
                json!({"project_id":project,"issuer_id":caller.issuer_id}),
            ),
            None => (
                "POST /v1/auth/issuers/{id}/revoke",
                format!("/v1/auth/issuers/{}/revoke", caller.issuer_id),
                json!({"issuer_id":caller.issuer_id}),
            ),
        };
        let owner = &self.db.owner;
        let admission = self.mint(owner).await;
        let envelope = self
            .owner_headers(template, project, &args, &admission)
            .await;
        let request = self
            .request(Method::POST, &path)
            .bearer_auth(&owner.access_token)
            .header("Checklist-Command-Id", admission.id.to_string())
            .header("Checklist-Command-Admission", &admission.proof);
        json_response(
            sign(request, owner, &envelope, &self.db.owner_key),
            StatusCode::OK,
        )
        .await;
    }
}
