use crate::identity_fixture::{Fixture, Key, machine_approval, native_binding, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Audience, KeyPurpose, Permission, encode_secret};
use checklist_store_admission::queues::WorkerLane;
use checklist_store_identity::Credentials;
use reqwest::{Client, StatusCode};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

struct Server {
    fixture: Fixture,
    client: Client,
    base: String,
    app: tokio::task::JoinHandle<()>,
    worker: tokio::sync::OnceCell<Credentials>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.app.abort();
    }
}

impl Server {
    async fn start() -> Self {
        let fixture = Fixture::new().await;
        fixture
            .store
            .prepare_event_window()
            .await
            .expect("owned event partitions");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        fn project(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }
        let router = checklist_api::projects::router(fixture.service.clone(), project).merge(
            checklist_api::owner_settings_slice::router(fixture.service.clone(), project),
        );
        let app = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap();
        Self {
            fixture,
            client,
            base,
            app,
            worker: tokio::sync::OnceCell::new(),
        }
    }

    async fn signed(&self, method: &str, args: &Value) -> reqwest::RequestBuilder {
        let mut wire = args.clone();
        let mut logical = args.as_object().unwrap().clone();
        let tag = wire.as_object_mut().unwrap().remove("if_match");
        let project = logical.remove("project_id");
        let signed = sign_command(
            &self.fixture,
            method,
            project.as_ref().and_then(Value::as_str),
            &json!(logical),
        )
        .await;
        let mutation = signed.mutation();
        let mut request = self
            .client
            .post(format!("{}/v1/commands/{method}", self.base))
            .bearer_auth(&self.fixture.owner.access_token)
            .header("checklist-command-id", mutation.command_id)
            .header("checklist-command-admission", mutation.admission.unwrap())
            .header("checklist-device-id", &signed.headers.device_id)
            .header(
                "checklist-challenge-id",
                signed.headers.challenge_id.to_string(),
            )
            .header(
                "checklist-signature",
                encode_secret(signed.headers.signature.as_bytes()),
            )
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&wire).unwrap());
        if let Some(tag) = tag {
            request = request.header("if-match", tag.as_str().unwrap());
        }
        request
    }

    fn read(&self, method: &str, args: &Value) -> reqwest::RequestBuilder {
        self.read_as(method, args, &self.fixture.owner.access_token)
    }

    fn read_as(&self, method: &str, args: &Value, access: &str) -> reqwest::RequestBuilder {
        let mut args = args.as_object().unwrap().clone();
        let p = args.remove("project_id");
        let project = p.as_ref().and_then(Value::as_str);
        let scope = || format!("/v1/projects/{}", project.expect("scoped fixture"));
        let path = match method {
            "project_list" => "/v1/projects".into(),
            "taxonomy_get" => format!("{}/taxonomy", scope()),
            "epic_list" => format!("{}/epics", scope()),
            "policy_get" => format!("{}/policy", scope()),
            "relation_list" if !args.contains_key("task_id") && !args.contains_key("key") => {
                format!("{}/relations", scope())
            }
            "relation_list" | "task_get" => {
                let id = args
                    .remove("task_id")
                    .or_else(|| args.remove("key"))
                    .expect("fixture task reference");
                let tail = if method == "relation_list" {
                    "/relations"
                } else {
                    ""
                };
                format!("{}/tickets/{}{tail}", scope(), id.as_str().unwrap())
            }
            "task_list" => project.map_or_else(
                || "/v1/tickets".to_owned(),
                |_| format!("{}/tickets", scope()),
            ),
            _ => panic!("unknown read"),
        };
        let params = args
            .into_iter()
            .map(|(key, value)| {
                (
                    key,
                    match value {
                        Value::String(text) => text,
                        _ => value.to_string(),
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.base)).unwrap();
        if !params.is_empty() {
            url.query_pairs_mut().extend_pairs(params);
        }
        self.client.get(url).bearer_auth(access)
    }

    async fn invoke(&self, method: &str, args: &Value) -> Value {
        if method.starts_with("fixture_") {
            return json!({"data":self.seed(method,args).await});
        }
        let read = matches!(
            method,
            "project_list"
                | "taxonomy_get"
                | "epic_list"
                | "task_get"
                | "task_list"
                | "relation_list"
                | "policy_get"
        );
        let req = if read {
            self.read(method, args)
        } else {
            self.signed(method, args).await
        };
        if matches!(method, "status_retire" | "relation_import" | "epic_delete") {
            let replay = req.try_clone().expect("replayable original wire request");
            let id = self.accept(req).await;
            assert_eq!(self.accept(replay).await, id);
            return self.finish(&id).await;
        }
        self.read_result(req, args, read && method == "task_get")
            .await
    }

    async fn read_result(
        &self,
        req: reqwest::RequestBuilder,
        args: &Value,
        verify_etag: bool,
    ) -> Value {
        let reply = req.send().await.expect("loopback HTTP response");
        let status = reply.status();
        let etag = reply.headers().get("etag").cloned();
        let result: Value =
            serde_json::from_slice(&reply.bytes().await.unwrap()).expect("HTTP result object");
        if verify_etag && status.is_success() {
            let tag = etag.expect("revision-scoped ETag");
            let repeat = self
                .read("task_get", args)
                .header("if-none-match", tag)
                .send()
                .await
                .unwrap();
            assert_eq!(repeat.status(), StatusCode::NOT_MODIFIED);
        }
        result
    }

    async fn worker_call(&self, method: &str, args: &Value) -> Value {
        let access = &self.worker.get().expect("broker fixture").access_token;
        let request = match method {
            "project_list" | "task_list" | "task_get" => self.read_as(method, args, access),
            _ => {
                let admission = self
                    .fixture
                    .service
                    .mint(access, Audience::Agent)
                    .await
                    .unwrap();
                self.client
                    .post(format!("{}/v1/commands/{method}", self.base))
                    .bearer_auth(access)
                    .header("checklist-command-id", admission.command_id.to_string())
                    .header("checklist-command-admission", admission.proof())
                    .body(args.to_string())
            }
        };
        let response = request.send().await.unwrap();
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
    }

    async fn enroll_worker(&self, project: &str) {
        let key = Key::new();
        let target = key.target("fixture-3a-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        // No project_create: the shared 3A fixture and the frozen Swift app expect
        // this worker's create to be refused (CL-585 gates it by capability).
        let caps = [
            "project_edit",
            "project_list",
            "status_create",
            "task_create",
            "task_list",
            "task_get",
            "settings_read",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
        approval.workspaces[0].project_id = project.to_owned();
        approval.workspaces[0].capabilities = caps.clone();
        let machine = self
            .fixture
            .enroll_machine_target(&key, target, approval)
            .await;
        let mut binding = native_binding();
        binding.capabilities = caps;
        let worker = self.fixture.agent(&key, &machine, &binding).await;
        assert!(self.worker.set(worker).is_ok());
    }

    async fn accept(&self, request: reqwest::RequestBuilder) -> String {
        let response = request.send().await.expect("operation admission");
        let status = response.status();
        let headers = response.headers().clone();
        let envelope: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(status, StatusCode::ACCEPTED, "{envelope}");
        assert_eq!(envelope["command_outcome"], "accepted");
        assert!(envelope["command_id"].as_str().is_some());
        let id = envelope["operation_id"].as_str().unwrap();
        let location = format!("/v1/operations/{id}");
        assert_eq!(headers["location"], location);
        id.to_owned()
    }

    async fn operation(&self, id: &str) -> Value {
        let response = self
            .client
            .get(format!("{}/v1/operations/{id}", self.base))
            .bearer_auth(&self.fixture.owner.access_token)
            .send()
            .await
            .unwrap();
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
    }

    async fn finish(&self, id: &str) -> Value {
        assert_eq!(self.operation(id).await["data"]["state"], "queued");
        let lane = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        let leases = self.fixture.store.claim_jobs(&lane, 1).await.unwrap();
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].target_id, id);
        checklist_store_runtime::base::fixture::run_project_operation(
            &self.fixture.service,
            &leases[0],
        )
        .await
        .unwrap();
        self.operation(id).await
    }
}

async fn seed_tickets(server: &Server, count: i32) -> (Value, Value, Value, Vec<String>) {
    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Scale fixture","key_prefix":"SF"}),
        )
        .await;
    let project = project["data"]["id"].clone();
    let epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":project,"name":"Source"}),
        )
        .await;
    let epic = epic["data"]["id"].clone();
    let status = server
        .invoke(
            "status_create",
            &json!({"project_id":project,"name":"Source queue","category":"queued"}),
        )
        .await;
    let status = status["data"]["id"].clone();
    let ids = insert_tickets(
        server,
        project.as_str().unwrap(),
        epic.as_str().unwrap(),
        status.as_str().unwrap(),
        count,
    )
    .await;
    (project, epic, status, ids)
}

async fn insert_tickets(
    server: &Server,
    project: &str,
    epic: &str,
    status: &str,
    count: i32,
) -> Vec<String> {
    sqlx::query_scalar("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority)
        SELECT $1,gen_random_uuid()::text,'SF-'||n,1,$2,$3,'Fixture ticket','Synthetic brief','work','draft','normal'
        FROM generate_series(1,$4) n RETURNING id::text")
        .bind(project).bind(epic).bind(status).bind(count)
        .fetch_all(&server.fixture.pool).await.unwrap()
}

async fn event_head(server: &Server) -> i64 {
    sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap()
}

fn history_row(kind: &str, entity: Option<&str>, data: &Value, args: &Value) -> Value {
    let ids = args["ids"].as_array().unwrap();
    let position = entity.map(|id| {
        ids.iter()
            .position(|task| task == id)
            .map(|index| index as i64)
            .unwrap_or_else(|| {
                assert!(id == args["status_id"], "unexpected event entity");
                -1
            })
    });
    let source = data
        .get("from_status_id")
        .map(|status| status == &args["source_status_id"]);
    let target = data
        .get("to_status_id")
        .map(|status| status == &args["target_status_id"]);
    let command = data.get("command_id").map(|id| id == &args["command_id"]);
    let mut reason = data["reason"].clone();
    if let Some((original, actual)) = args["original_command_id"].as_str().zip(reason.as_str()) {
        assert_eq!(actual, format!("Undo of bulk change {original}"));
        reason = json!("Undo of the original command");
    }
    json!([
        kind,
        position,
        reason,
        source,
        target,
        command,
        data["affected_count"]
    ])
}

fn task_selection(ids: &[String], revision: i64) -> Vec<Value> {
    ids.iter()
        .map(|id| json!({"task_id":id,"expected_revision":revision}))
        .collect()
}

#[path = "seed.rs"]
mod seed;

#[path = "scripted_comparison.rs"]
mod scripted_comparison;
pub(crate) use scripted_comparison::run;

#[path = "history_and_remap.rs"]
mod history_and_remap;
pub(crate) use history_and_remap::{
    epic_delete_resets_event_cursor, event_page_boundaries, measure_project_writes,
    remap_boundaries,
};

#[path = "authority_and_conditionals.rs"]
mod authority_and_conditionals;
pub(crate) use authority_and_conditionals::authority_and_conditionals;

#[path = "triage_order.rs"]
mod triage_order;
pub(crate) use triage_order::triage_member_ordering;

#[path = "ticket_contract.rs"]
pub(crate) mod ticket_contract;
