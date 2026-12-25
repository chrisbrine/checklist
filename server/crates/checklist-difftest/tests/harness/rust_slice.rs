use crate::identity_fixture::{
    Fixture, OWNER_ID, OWNER_PRINCIPAL, PROJECT, command_digest, native_binding,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Envelope, Permission};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use std::{net::SocketAddrV4, time::Duration};
use uuid::Uuid;

pub(super) const SAVE: &str = "project_settings_save";
pub(super) const GET: &str = "project_settings_get";

pub(super) struct RustSlice {
    fixture: Fixture,
    project_id: String,
    client: Client,
    base: String,
    worker: String,
    task: tokio::task::JoinHandle<()>,
}

impl RustSlice {
    pub(super) async fn start(listener: SocketAddrV4) -> Result<Self, String> {
        fn project(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }

        validate_database()?;

        // Bind an unused owned origin. Never send fixture credentials to an existing listener.
        let socket = tokio::net::TcpListener::bind(listener)
            .await
            .map_err(|_| "Rust fixture origin could not be bound")?;
        let base = format!(
            "http://{}",
            socket
                .local_addr()
                .map_err(|_| "Rust fixture address unavailable")?
        );
        let (fixture, project_id, worker) = seed_rust_fixture().await?;
        let router =
            checklist_api_identity::identity::router(fixture.service.clone(), project, |_| false).merge(
                checklist_api::owner_settings_slice::router(fixture.service.clone(), project),
            );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| "Rust HTTP client unavailable")?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(socket, router).await;
        });
        Ok(Self {
            fixture,
            project_id,
            client,
            base,
            worker,
            task,
        })
    }

    pub(super) fn project(&self) -> &str {
        &self.project_id
    }

    pub(super) fn metadata(&self) -> Value {
        let digest = std::env::current_exe()
            .ok()
            .and_then(|path| crate::script::file_digest(&path).ok());
        json!({"binary_sha256": digest, "protocol":"HTTP/1.1", "transport":"3A0 app HTTP",
            "capabilities":[GET, SAVE], "stderr":"no separate service process"})
    }

    pub(super) async fn invoke(
        &self,
        role: &str,
        method: &str,
        parameters: Value,
    ) -> Result<Value, String> {
        let project = self.project();
        if parameters["project_id"] != project {
            return Err("Rust fixture project mismatch".into());
        }
        if (role, method) == ("worker", GET) {
            return self.read_settings(project).await;
        }
        if method != SAVE || !["owner", "worker"].contains(&role) {
            return Err("Rust fixture route unavailable".into());
        }
        let previous_sequence = self.event_sequence().await?;
        let (id, signed, request) = self.save_request(role, parameters).await?;
        let (status, reply) = exchange(request).await?;
        if status != StatusCode::OK {
            if role != "worker" || status != StatusCode::FORBIDDEN {
                return Err(format!(
                    "Rust settings save HTTP status {}",
                    status.as_u16()
                ));
            }
            return self.worker_denial(id, &reply, previous_sequence).await;
        }
        let envelope = signed.ok_or("worker unexpectedly wrote settings")?;
        if envelope.command_id != id
            || reply["command_outcome"] != "succeeded"
            || reply["command_id"] != json!(id)
        {
            return Err("signed Rust response did not match the admitted intent".into());
        }
        let mut result = settings(&reply["data"], project)?;
        self.correlate(
            id,
            envelope.challenge_id,
            &reply["data"],
            &mut result,
            previous_sequence,
        )
        .await?;
        Ok(result)
    }

    async fn read_settings(&self, project: &str) -> Result<Value, String> {
        let (status, response) = exchange(
            self.client
                .get(format!("{}/v1/projects/{project}/settings", self.base))
                .bearer_auth(&self.worker),
        )
        .await?;
        if status != StatusCode::OK {
            return Err(format!(
                "Rust settings read HTTP status {}",
                status.as_u16()
            ));
        }
        settings(&response["data"], project)
    }

    async fn save_request(
        &self,
        role: &str,
        mut parameters: Value,
    ) -> Result<(Uuid, Option<Envelope>, RequestBuilder), String> {
        let project = self.project();
        let owner = &self.fixture.owner.access_token;
        let bearer = if role == "owner" { owner } else { &self.worker };
        let (_, intent) = successful(
            self.client
                .post(format!("{}/v1/command-admissions", self.base))
                .bearer_auth(bearer),
        )
        .await?;
        let id: Uuid = serde_json::from_value(intent["command_id"].clone())
            .map_err(|_| "invalid Rust command admission ID")?;
        let proof = intent["command_admission"]
            .as_str()
            .ok_or("missing Rust command admission")?;
        parameters
            .as_object_mut()
            .ok_or("invalid Rust settings parameters")?
            .remove("project_id");
        let signed = if role == "owner" {
            Some(
                self.owner_challenge(owner, project, id, &parameters)
                    .await?,
            )
        } else {
            None
        };
        parameters["project_id"] = json!(project);
        parameters["command_id"] = json!(id);
        let mut request = self
            .client
            .post(format!("{}/v1/commands/{SAVE}", self.base))
            .bearer_auth(bearer)
            .header("Content-Type", "application/json")
            .header("Checklist-Command-Admission", proof)
            .body(parameters.to_string());
        if let Some(ref envelope) = signed {
            request = request
                .header("Checklist-Device-Id", OWNER_ID)
                .header("Checklist-Challenge-Id", envelope.challenge_id.to_string())
                .header(
                    "Checklist-Signature",
                    self.fixture.owner_key.wire_signature(envelope),
                );
        }
        Ok((id, signed, request))
    }

    async fn owner_challenge(
        &self,
        owner: &str,
        project: &str,
        id: Uuid,
        parameters: &Value,
    ) -> Result<Envelope, String> {
        let (_, reply) = successful(
            self.client
                .post(format!("{}/v1/auth/owner/challenges", self.base))
                .bearer_auth(owner)
                .header("Content-Type", "application/json")
                .body(
                    json!({
                        "method":SAVE,"project_id":project,"command_id":id,
                        "payload_sha256":command_digest(SAVE, Some(project), parameters),
                    })
                    .to_string(),
                ),
        )
        .await?;
        serde_json::from_value::<Envelope>(reply["data"].clone())
            .map_err(|_| "invalid Rust owner challenge".into())
    }

    async fn event_sequence(&self) -> Result<i64, String> {
        sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM checklist.events")
            .fetch_one(&self.fixture.pool)
            .await
            .map_err(|_| "Rust event sequence lookup failed".into())
    }

    async fn worker_denial(
        &self,
        id: Uuid,
        reply: &Value,
        previous_sequence: i64,
    ) -> Result<Value, String> {
        // HTTP has an unknown receipt outcome at the pre-admission fence.
        // Check both the journal and project history before reporting no effect.
        if reply["command_id"] != json!(id) || reply["command_outcome"] != "unknown" {
            return Err("Rust worker refusal did not preserve its pre-admission outcome".into());
        }
        let (persisted, new_event): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM checklist.commands WHERE command_id=$1),
             EXISTS (SELECT 1 FROM checklist.events WHERE project_id=$2 AND seq>$3)",
        )
        .bind(id.to_string())
        .bind(self.project())
        .bind(previous_sequence)
        .fetch_one(&self.fixture.pool)
        .await
        .map_err(|_| "Rust refusal receipt and event lookup failed")?;
        if persisted {
            return Err("Rust worker refusal admitted a command".into());
        }
        if new_event {
            return Err("Rust worker refusal produced a project event".into());
        }
        let code = reply["error"]["code"]
            .as_str()
            .filter(|code| checklist_difftest::invocation::valid_name(code))
            .ok_or("Rust settings refusal had no structured code")?;
        Ok(json!({"code":code,"effect":"denied_without_effect"}))
    }

    async fn correlate(
        &self,
        id: Uuid,
        proof: Uuid,
        response: &Value,
        result: &mut Value,
        previous_sequence: i64,
    ) -> Result<(), String> {
        self.verify_canonical_receipt(id, response).await?;
        let revision = result["revision"]
            .as_i64()
            .ok_or("Rust response needs an exact revision")?;
        let policy_revision = result["policy_revision"]
            .as_i64()
            .ok_or("Rust response needs an exact policy revision")?;
        let events = self.canonical_events(previous_sequence).await?;
        let [policy_event, settings_event] = events.as_slice() else {
            return Err("Rust owner save did not produce exactly two scoped events".into());
        };
        if events
            .iter()
            .any(|(_, _, actor, event_proof, event_revision, payload, _)| {
                actor != OWNER_PRINCIPAL
                    || *event_proof != Some(proof)
                    || *event_revision != Some(revision)
                    || payload["origin"] != "human_ui"
            })
            || policy_event.5["policy_revision"] != policy_revision
            || settings_event.5["atomic"] != true
        {
            return Err(
                "Rust events did not match the signed owner proof and exact revisions".into(),
            );
        }
        result["command_id"] = json!(id);
        result["caller"] = json!("owner");
        result["origin"] = json!("human_ui");
        result["outcome"] = json!("succeeded");
        result["events"] = events
            .iter()
            .map(|(id, kind, _, _, _, _, time)| json!({"id":id,"kind":kind,"occurred_at":time}))
            .collect();
        Ok(())
    }

    async fn verify_canonical_receipt(&self, id: Uuid, response: &Value) -> Result<(), String> {
        let receipt: Option<Value> = sqlx::query_scalar::<_, Value>(
            "SELECT result FROM checklist.commands WHERE command_id=$1 AND principal=$2
             AND project_id=$3 AND method=$4 AND state='succeeded' AND semantic_committed",
        )
        .bind(id.to_string())
        .bind(OWNER_PRINCIPAL)
        .bind(self.project())
        .bind(SAVE)
        .fetch_optional(&self.fixture.pool)
        .await
        .map_err(|_| "Rust canonical command read failed")?;
        if receipt.as_ref() != Some(response) {
            return Err("Rust canonical command result differed from the HTTP reply".into());
        }
        Ok(())
    }

    async fn canonical_events(
        &self,
        previous_sequence: i64,
    ) -> Result<Vec<CanonicalSettingsEvent>, String> {
        sqlx::query_as::<_, CanonicalSettingsEvent>(
            "SELECT id, kind, actor, owner_proof_id, entity_revision::bigint, payload,
             floor(extract(epoch FROM occurred_at))::bigint FROM checklist.events
             WHERE project_id=$1 AND entity_id=$1 AND seq>$2 ORDER BY seq LIMIT 3",
        )
        .bind(self.project())
        .bind(previous_sequence)
        .fetch_all(&self.fixture.pool)
        .await
        .map_err(|_| "Rust canonical event read failed".into())
    }
}

type CanonicalSettingsEvent = (
    String,
    String,
    String,
    Option<Uuid>,
    Option<i64>,
    Value,
    i64,
);

fn validate_database() -> Result<(), String> {
    let database = std::env::var("CHECKLIST_TEST_DATABASE_URL")
        .map_err(|_| "missing disposable PostgreSQL 19 database")?;
    let endpoint: PgConnectOptions = database
        .parse()
        .map_err(|_| "invalid disposable database URL")?;
    if endpoint.get_host() != "127.0.0.1"
        || endpoint.get_socket().is_some()
        || endpoint.get_database() != Some("differential")
    {
        return Err("expected an owned loopback PostgreSQL database named differential".into());
    }
    Ok(())
}

async fn seed_rust_fixture() -> Result<(Fixture, String, String), String> {
    let fixture = Fixture::new().await;
    fixture
        .store
        .prepare_event_window()
        .await
        .map_err(|_| "Rust fixture event partitions unavailable")?;
    let project_id = sqlx::query_scalar(
        "UPDATE checklist.projects SET agent_rule_changes='allowed', details=$2
         WHERE id=$1 RETURNING id",
    )
    .bind(PROJECT)
    .bind(json!({"policy":{"agent_rule_changes":"allowed"}}))
    .fetch_one(&fixture.pool)
    .await
    .map_err(|_| "could not seed the synthetic Rust project")?;
    let (machine_key, machine) = fixture.machine(Permission::Write).await;
    let worker = fixture
        .agent(&machine_key, &machine, &native_binding())
        .await
        .access_token;
    Ok((fixture, project_id, worker))
}

impl Drop for RustSlice {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn regression_rejects_an_event_from_a_denied_worker_save() {
    let rust = RustSlice::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    insert_unexpected_event(&rust, rust.project(), None).await;
    let previous_sequence = rust.event_sequence().await.unwrap();
    insert_unexpected_event(&rust, crate::identity_fixture::OTHER_PROJECT, None).await;
    let command = Uuid::new_v4();
    let reply = json!({
        "command_id":command, "command_outcome":"unknown", "error":{"code":"HUMAN_CHANNEL_REQUIRED"}
    });
    assert_eq!(
        rust.worker_denial(command, &reply, previous_sequence)
            .await
            .unwrap(),
        json!({"code":"HUMAN_CHANNEL_REQUIRED", "effect":"denied_without_effect"})
    );

    // Simulate an event without a command row or revision change in this isolated fixture.
    insert_unexpected_event(&rust, rust.project(), None).await;
    let error = rust
        .worker_denial(command, &reply, previous_sequence)
        .await
        .unwrap_err();
    assert_eq!(error, "Rust worker refusal produced a project event");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn regression_rejects_an_extra_owner_event_at_the_wrong_revision() {
    let rust = RustSlice::start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    insert_unexpected_event(&rust, rust.project(), Some(1)).await;
    let previous_sequence = rust.event_sequence().await.unwrap();
    let mut result = rust
        .invoke(
            "owner",
            SAVE,
            json!({
                "project_id":rust.project(), "expected_revision":1, "policy":{"agent_rule_changes":"owner_only"}
            }),
        )
        .await
        .unwrap();
    let command: Uuid = serde_json::from_value(result["command_id"].clone()).unwrap();
    let (reply, proof): (Value, Uuid) = sqlx::query_as(
        "SELECT commands.result, events.owner_proof_id FROM checklist.commands
         JOIN checklist.events USING (project_id)
         WHERE command_id=$1 AND events.kind='policy_updated'",
    )
    .bind(command.to_string())
    .fetch_one(&rust.fixture.pool)
    .await
    .unwrap();

    insert_unexpected_event(&rust, rust.project(), Some(1)).await;
    let error = rust
        .correlate(command, proof, &reply, &mut result, previous_sequence)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "Rust owner save did not produce exactly two scoped events"
    );
}

async fn insert_unexpected_event(rust: &RustSlice, project: &str, revision: Option<i64>) {
    sqlx::query(
        "WITH allocated AS (
             UPDATE checklist.installation SET event_head=event_head+1
             RETURNING event_head AS seq, clock_timestamp() AS occurred_at
         ), reserved AS (
             INSERT INTO checklist.event_ids (id,seq,occurred_at)
             SELECT $1,seq,occurred_at FROM allocated RETURNING id,seq,occurred_at
         )
         INSERT INTO checklist.events
             (id,seq,occurred_at,project_id,entity_id,entity_revision,actor,kind,visibility,payload)
         SELECT id,seq,occurred_at,$2,CASE WHEN $3::bigint IS NOT NULL THEN $2 END,$3,$4,
             'unexpected_settings_event','project','{}' FROM reserved",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(project)
    .bind(revision)
    .bind(OWNER_PRINCIPAL)
    .execute(&rust.fixture.pool)
    .await
    .unwrap();
}

pub(super) fn settings(data: &Value, project: &str) -> Result<Value, String> {
    if data["id"] != project {
        return Err("settings result had the wrong project identity".into());
    }
    Ok(
        json!({"id":data["id"],"revision":data["revision"],"settings_revision":data["settings_revision"],
        "policy_revision":data["policy_revision"],"agent_rule_changes":data["policy"]["agent_rule_changes"]}),
    )
}

async fn exchange(request: RequestBuilder) -> Result<(StatusCode, Value), String> {
    let mut response = request
        .send()
        .await
        .map_err(|_| "Rust fixture HTTP exchange failed")?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Rust fixture response unavailable")?
    {
        if chunk.len() > 64 * 1024 - body.len() {
            return Err("Rust fixture reply exceeded 64 KiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok((
        status,
        serde_json::from_slice(&body).map_err(|_| "invalid Rust fixture JSON")?,
    ))
}

async fn successful(request: RequestBuilder) -> Result<(StatusCode, Value), String> {
    let (status, reply) = exchange(request).await?;
    if status != StatusCode::OK {
        return Err(format!("Rust admission HTTP status {}", status.as_u16()));
    }
    Ok((status, reply))
}
