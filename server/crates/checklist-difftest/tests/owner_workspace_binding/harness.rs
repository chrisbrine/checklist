use super::*;
use axum::{Json, http::Extensions, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::{Audience, Envelope, Origin, Permission};
use checklist_store_identity::Credentials;
use identity_fixture::{Fixture, Key, command_digest, native_binding};
use reqwest::{Client, RequestBuilder, Url};

const ORIGIN: &str = "https://identity.example";

pub(super) struct Harness {
    pub(super) fixture: Fixture,
    client: Client,
    url: Url,
    task: tokio::task::JoinHandle<()>,
}

pub(super) struct Machine {
    key: Key,
    id: String,
    generation: i64,
    root: Uuid,
    fingerprint: Digest,
}

pub(super) struct Signed {
    method: String,
    data: Value,
    id: Uuid,
    nonce: String,
    owner_challenge: Uuid,
    owner_signature: String,
}

impl Harness {
    pub(super) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        sqlx::raw_sql(include_str!("records.sql"))
            .execute(&fixture.pool)
            .await
            .unwrap();
        let receiver = tokio::sync::watch::channel(()).1;
        let config = Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: fixture.service.clone(),
            verifier: [42; 32],
            cursor_key: [62; 32],
            key_version: 1,
            origin: Origin::parse(ORIGIN).unwrap(),
            transfer_origin: None,
            objects: None,
        };
        let ordinary = Registry::new(
            config,
            receiver,
            |_: &Extensions, data| Json(data.clone()).into_response(),
            |_, raw| raw.to_owned().into_response(),
            |_, _| None,
        )
        .routers()
        .ordinary;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, ordinary).await.unwrap() });
        Self {
            fixture,
            client: Client::builder().no_proxy().build().unwrap(),
            url,
            task,
        }
    }

    pub(super) async fn machine(&self) -> Machine {
        let (key, machine) = self.fixture.machine(Permission::Write).await;
        Machine::new(key, machine)
    }

    pub(super) async fn machine_with_reader(&self) -> (Machine, Credentials) {
        let (key, machine) = self.fixture.machine(Permission::Write).await;
        let mut binding = native_binding();
        binding.roles.retain(|role| role == "worker");
        binding
            .capabilities
            .retain(|capability| capability == "settings_read");
        let reader = self.fixture.agent(&key, &machine, &binding).await;
        (Machine::new(key, machine), reader)
    }

    pub(super) async fn bind(&self, machine: &Machine, expected_revision: i64) -> Value {
        self.command(
            BIND,
            PROJECT,
            machine.bind_args(expected_revision),
            Some(machine),
        )
        .await
    }

    pub(super) async fn revoke_machine_grant(&self, machine: &Machine) {
        self.revoke_grant(&machine.id).await;
    }

    pub(super) async fn revoke_owner_grant(&self) {
        self.revoke_grant(&self.fixture.owner.issuer_id).await;
    }

    async fn revoke_grant(&self, issuer: &str) {
        sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
            .bind(PROJECT).bind(issuer).execute(&self.fixture.pool).await.unwrap();
    }

    pub(super) async fn settings(&self, project: &str) -> Value {
        self.settings_as(project, &self.fixture.owner).await
    }

    pub(super) async fn settings_as(&self, project: &str, caller: &Credentials) -> Value {
        let url = self
            .url
            .join(&format!("v1/projects/{project}/settings"))
            .unwrap();
        let request = self.client.get(url).bearer_auth(&caller.access_token);
        reply(request, StatusCode::OK).await["data"].clone()
    }

    pub(super) async fn read(&self, method: &str, query: &[(&str, &str)]) -> Value {
        let mut url = self.url.join(&format!("v1/queries/{method}")).unwrap();
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        reply(
            self.client
                .get(url)
                .bearer_auth(&self.fixture.owner.access_token),
            StatusCode::OK,
        )
        .await["data"]
            .clone()
    }

    pub(super) async fn command(
        &self,
        method: &str,
        project: &str,
        args: Value,
        signer: Option<&Machine>,
    ) -> Value {
        let signed = self.signed(method, project, args, signer).await;
        self.send(&signed, StatusCode::OK).await["data"].clone()
    }

    pub(super) async fn refused(
        &self,
        method: &str,
        project: &str,
        args: Value,
        signer: &Machine,
        expected: (StatusCode, &str),
    ) {
        let signed = self.signed(method, project, args, Some(signer)).await;
        assert_eq!(
            self.send(&signed, expected.0).await["error"]["code"],
            expected.1
        );
    }

    pub(super) async fn signed(
        &self,
        method: &str,
        project: &str,
        args: Value,
        signer: Option<&Machine>,
    ) -> Signed {
        self.signed_with_ttl(method, project, args, signer, 45)
            .await
    }

    pub(super) async fn signed_with_ttl(
        &self,
        method: &str,
        project: &str,
        mut args: Value,
        signer: Option<&Machine>,
        ttl_secs: i64,
    ) -> Signed {
        let owner = &self.fixture.owner;
        let service = &self.fixture.service;
        let admission = service
            .mint(&owner.access_token, Audience::Owner)
            .await
            .unwrap();
        let id = admission.command_id.as_uuid();
        if let Some(signer) = signer {
            let nonce = admission.proof().strip_prefix("v1.").unwrap();
            let envelope = self
                .envelope(signer, (method, project), &args, (id, nonce), ttl_secs)
                .await;
            args["machine_proof"] = json!({"machine_id":signer.id,
                "machine_generation":signer.generation,"machine_grant_generation":1,
                "expires_at":envelope.expires_at.parse::<i64>().unwrap(),
                "signature":signer.key.wire_signature(&envelope)});
        }
        let proof = service
            .owner_challenge(
                &owner.access_token,
                method,
                Some(project),
                id,
                command_digest(method, Some(project), &args),
            )
            .await
            .unwrap();
        args["project_id"] = json!(project);
        Signed {
            method: method.into(),
            data: args,
            id,
            nonce: admission.proof().to_owned(),
            owner_challenge: proof.envelope.challenge_id,
            owner_signature: self.fixture.owner_key.wire_signature(&proof.envelope),
        }
    }

    async fn envelope(
        &self,
        machine: &Machine,
        route: (&str, &str),
        args: &Value,
        command: (Uuid, &str),
        ttl_secs: i64,
    ) -> Envelope {
        let (server_id, incarnation, epoch, now): (Uuid, Uuid, i64, i64) = sqlx::query_as(
            "SELECT server_id,incarnation,authority_epoch::bigint,
                floor(extract(epoch FROM clock_timestamp()))::bigint
             FROM checklist.installation WHERE singleton",
        )
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        let expires = now + ttl_secs;
        let owner = &self.fixture.owner;
        let generation = owner.issuer_generation.parse::<i64>().unwrap();
        let payload_sha256 = Digest::canonical(&(
            "checklist-owner-workspace-v1",
            &owner.issuer_id,
            generation,
            epoch,
            1,
            machine.fingerprint,
            args,
        ))
        .unwrap();
        Envelope {
            v: 1,
            purpose: "owner_workspace".into(),
            server_id,
            incarnation,
            origin: ORIGIN.into(),
            issuer_id: machine.id.clone(),
            issuer_generation: machine.generation.to_string(),
            challenge_id: command.0,
            challenge_nonce: command.1.into(),
            expires_at: expires.to_string(),
            method: route.0.into(),
            project_id: Some(route.1.into()),
            command_id: command.0,
            payload_sha256,
        }
    }

    pub(super) async fn send(&self, signed: &Signed, status: StatusCode) -> Value {
        let request = self
            .client
            .post(
                self.url
                    .join(&format!("v1/commands/{}", signed.method))
                    .unwrap(),
            )
            .bearer_auth(&self.fixture.owner.access_token)
            .header("Checklist-Command-Id", signed.id.to_string())
            .header("Checklist-Command-Admission", &signed.nonce)
            .header("Checklist-Device-Id", &self.fixture.owner.issuer_id)
            .header("Checklist-Challenge-Id", signed.owner_challenge.to_string())
            .header("Checklist-Signature", &signed.owner_signature)
            .header("Content-Type", "application/json")
            .body(signed.data.to_string());
        reply(request, status).await
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Machine {
    fn new(key: Key, machine: Credentials) -> Self {
        let root = Uuid::new_v4();
        let fingerprint =
            Digest::canonical(&("checklist-cli-workspace-v1", root, "4", "19")).unwrap();
        Self {
            key,
            id: machine.issuer_id,
            generation: machine.issuer_generation.parse().unwrap(),
            root,
            fingerprint,
        }
    }

    pub(super) fn bind_args(&self, revision: i64) -> Value {
        json!({"expected_revision":revision,"root":{"root_ref":self.root,"device":"4","inode":"19",
            "root_fingerprint":self.fingerprint,"label":"Synthetic workspace"}})
    }

    pub(super) fn with_wrong_key(&self) -> Self {
        Self {
            key: Key::new(),
            id: self.id.clone(),
            generation: self.generation,
            root: self.root,
            fingerprint: self.fingerprint,
        }
    }
}

async fn reply(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(actual, status, "{}", body["error"]["code"]);
    body
}
