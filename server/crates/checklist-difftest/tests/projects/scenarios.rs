use crate::identity_fixture::{Fixture, Key, machine_approval, native_binding, pair, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{
    Audience, EnrollmentPurpose, KeyPurpose, Permission, encode_secret,
};
use checklist_store::{identity::Credentials, queues::WorkerLane};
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
        let reply = req.send().await.expect("loopback HTTP response");
        let status = reply.status();
        let etag = reply.headers().get("etag").cloned();
        let result: Value =
            serde_json::from_slice(&reply.bytes().await.unwrap()).expect("HTTP result object");
        if read && status.is_success() && method == "task_get" {
            let tag = etag.expect("revision-scoped ETag");
            let repeat = self
                .read(method, args)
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
        let caps = [
            "project_create",
            "project_edit",
            "project_list",
            "status_create",
            "task_list",
            "task_get",
            "settings_read",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
        approval.workspaces[0].project_id = project.to_owned();
        approval.workspaces[0].capabilities = caps.clone();
        let purpose = EnrollmentPurpose::MachineEnroll;
        let args = json!({"purpose":purpose,"target":target,"machine":approval});
        let signed = sign_command(
            &self.fixture,
            "POST /v1/auth/machines/enrollments",
            None,
            &args,
        )
        .await;
        let (_, approved) = self
            .fixture
            .service
            .approve_enrollment(
                &self.fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .unwrap();
        let machine = pair(
            &self.fixture.service,
            Audience::Machine,
            &approved.unwrap(),
            &key,
        )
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
        self.fixture
            .service
            .run_project_operation(&leases[0])
            .await
            .unwrap();
        self.operation(id).await
    }

    async fn seed(&self, method: &str, args: &Value) -> Value {
        let db = &self.fixture.pool;
        let project = args["project_id"].as_str();
        match method {
            "fixture_record" => {
                let body = args["body"].as_str().unwrap_or_default().to_owned()
                    + &"x".repeat(args["body_size"].as_u64().unwrap_or(0) as usize);
                let id = Uuid::new_v4().to_string();
                if args["family"] == "message" {
                    sqlx::query("INSERT INTO checklist.messages
                        (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
                        VALUES($1,$2,1,$3,'fixture','system','system','note','all',$4,statement_timestamp())")
                        .bind(project).bind(id).bind(args["task_id"].as_str()).bind(body).execute(db).await.unwrap();
                } else {
                    let reference = args["target"].as_str().unwrap();
                    let nested = if args["nested_key"] == true {
                        json!({(reference):true})
                    } else {
                        json!({"value":reference})
                    };
                    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
                        VALUES($1,$2,'fixture_note_ref',1,$3)")
                        .bind(id).bind(project).bind(json!({"nested":nested})).execute(db).await.unwrap();
                }
            }
            "fixture_event" => {
                let id = Uuid::new_v4().to_string();
                let mut tx = db.begin().await.unwrap();
                let (seq, at): (i64, String) = sqlx::query_as(
                    "UPDATE checklist.installation SET event_head=event_head+1
                    RETURNING event_head,clock_timestamp()::text",
                )
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3::text::timestamptz)")
                    .bind(&id).bind(seq).bind(&at).execute(&mut *tx).await.unwrap();
                sqlx::query("INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,payload)
                    VALUES($1,$2,$3::text::timestamptz,$4,$5,'fixture',$6,'project','{}')")
                    .bind(id).bind(seq).bind(at).bind(project).bind(args["entity_id"].as_str()).bind(args["kind"].as_str())
                    .execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
            }
            "fixture_epic_revision" => {
                sqlx::query("UPDATE checklist.epics SET revision=$3 WHERE project_id=$1 AND id=$2")
                    .bind(project)
                    .bind(args["epic_id"].as_str())
                    .bind(args["revision"].as_i64())
                    .execute(db)
                    .await
                    .unwrap();
            }
            "fixture_order" => {
                for (index, task) in args["task_ids"].as_array().unwrap().iter().enumerate() {
                    sqlx::query(
                        "UPDATE checklist.tickets SET sort_order=$3 WHERE project_id=$1 AND id=$2",
                    )
                    .bind(project)
                    .bind(task.as_str())
                    .bind(index as i64)
                    .execute(db)
                    .await
                    .unwrap();
                }
            }
            "fixture_activate" => {
                sqlx::query("UPDATE checklist.tickets SET status_id=(SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active')
                    WHERE project_id=$1 AND id=$2").bind(project).bind(args["task_id"].as_str()).execute(db).await.unwrap();
            }
            "fixture_triage" => {
                let id = Uuid::new_v4().to_string();
                let number: i64 = sqlx::query_scalar(
                    "UPDATE checklist.projects SET next_triage_number=next_triage_number+1
                    WHERE id=$1 RETURNING next_triage_number-1",
                )
                .bind(project)
                .fetch_one(db)
                .await
                .unwrap();
                let prefix: String =
                    sqlx::query_scalar("SELECT key_prefix FROM checklist.projects WHERE id=$1")
                        .bind(project)
                        .fetch_one(db)
                        .await
                        .unwrap();
                let tasks = args["task_ids"].as_array().unwrap();
                sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name,details) VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(project).bind(&id).bind(format!("{prefix}-T{number}")).bind(tasks.len() as i64+1)
                    .bind(args["name"].as_str()).bind(json!({"purpose":args["purpose"]})).execute(db).await.unwrap();
                for task in tasks {
                    sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
                        VALUES($1,$2,1,$3,$4,statement_timestamp())").bind(project).bind(Uuid::new_v4().to_string())
                        .bind(&id).bind(task.as_str()).execute(db).await.unwrap();
                }
                return json!({"id":id});
            }
            "fixture_request" => {
                sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
                    form_revision,blocking,state,created_at,form) VALUES($1,$2,1,$3,'system','fixture',1,false,$4,$5::text::timestamptz,$6)")
                    .bind(project).bind(args["request_id"].as_str()).bind(args["task_id"].as_str()).bind(args["state"].as_str())
                    .bind(args["created_at"].as_str()).bind(json!({"title":args["title"]})).execute(db).await.unwrap();
            }
            "fixture_relation_revision" => {
                return sqlx::query_scalar(
                    "SELECT jsonb_build_object('state',state,'revision',revision)
                     FROM checklist.relations WHERE project_id=$1 AND id=$2",
                )
                .bind(project)
                .bind(args["relation_id"].as_str())
                .fetch_one(db)
                .await
                .unwrap();
            }
            "fixture_project" => {
                return sqlx::query_scalar(
                    "SELECT jsonb_build_object('id',id,'revision',revision,'archived',archived)
                     FROM checklist.projects WHERE id=$1",
                )
                .bind(project)
                .fetch_one(db)
                .await
                .unwrap();
            }
            "fixture_worker" => self.enroll_worker(project.unwrap()).await,
            "fixture_policy" => {
                sqlx::query("UPDATE checklist.projects SET details=details || jsonb_build_object('policy',$2::jsonb) WHERE id=$1")
                    .bind(project).bind(&args["policy"]).execute(db).await.unwrap();
            }
            "fixture_epics" => {
                let count = args["count"].as_i64().unwrap() as i32;
                let ids: Vec<String> = sqlx::query_scalar("INSERT INTO checklist.epics(project_id,id,key,revision,name)
                    SELECT $1,gen_random_uuid()::text,CASE WHEN n=1 THEN 'RD-COLLIDE' WHEN n=2 THEN 'rd-collide'
                    ELSE 'RD-G'||n END,1,'Fixture group '||n FROM generate_series(1,$2) n RETURNING id::text")
                    .bind(project).bind(count).fetch_all(db).await.unwrap();
                return json!({"ids":ids});
            }
            "fixture_epic_count" => {
                let mut args = json!({"project_id":project});
                let mut groups = Vec::new();
                for _ in 0..2 {
                    let response = self.read("epic_list", &args).send().await.unwrap();
                    let result: Value =
                        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
                    let batch = result["data"]["groups"].as_array().unwrap();
                    groups.extend(batch.iter().map(|group| group["name"].clone()));
                    if let Some(cursor) = result["data"]["next_cursor"].as_str() {
                        args["cursor"] = json!(cursor);
                    } else {
                        break;
                    }
                }
                return json!({"names":groups});
            }
            "fixture_import_replay" => {
                let import = &args["import"];
                let call = self.signed("relation_import", import).await;
                let replay = call.try_clone().unwrap();
                let operation = self.accept(call).await;
                let first = self.finish(&operation).await;
                let second: Value =
                    serde_json::from_slice(&replay.send().await.unwrap().bytes().await.unwrap())
                        .unwrap();
                assert_eq!(first, second);
                let relation = &first["data"]["relations"][0];
                let alias = &first["data"]["aliases"][0];
                let stored: (String,String) = sqlx::query_as(
                    "SELECT (SELECT to_jsonb(created_at) #>> '{}' FROM checklist.relations WHERE project_id=$1 AND id=$2),
                            (SELECT to_jsonb(created_at) #>> '{}' FROM checklist.workflow_records WHERE project_id=$1 AND id=$3)",
                ).bind(project).bind(relation["id"].as_str()).bind(alias["id"].as_str()).fetch_one(db).await.unwrap();
                assert_eq!(relation["created_at"], stored.0);
                assert_eq!(alias["created_at"], stored.1);
                return json!({"edge_timestamp": relation["created_at"].is_string(), "alias_timestamp":alias["created_at"].is_string()});
            }
            "fixture_guard" => {
                let task = args["task_id"].as_str();
                let state = args["state"].as_str().unwrap();
                match args["kind"].as_str().unwrap() {
                    "attempt" => {
                        sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
                            VALUES($1,'fixture-attempt',1,$2,'implement',$3) ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                            .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                        sqlx::query("UPDATE checklist.tickets SET active_attempt_id=CASE WHEN $3='active' THEN 'fixture-attempt' ELSE NULL END
                            WHERE project_id=$1 AND id=$2").bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    "verification" => {
                        sqlx::query("UPDATE checklist.tickets SET details=(details-'active_verification_request_id') ||
                            CASE WHEN $3='active' THEN jsonb_build_object('active_verification_request_id','fixture-verification') ELSE '{}'::jsonb END
                            WHERE project_id=$1 AND id=$2").bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    "request" => {
                        sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
                            form_revision,blocking,state,created_at,updated_at,form) VALUES($1,'fixture-request',1,$2,'system','fixture',
                            1,true,$3,statement_timestamp(),statement_timestamp(),'{}') ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                            .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    "review" => {
                        sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
                            VALUES($1,'fixture-manifest',1,$2,sha256('fixture'::bytea),1,statement_timestamp(),'{}') ON CONFLICT DO NOTHING")
                            .bind(project).bind(task).execute(db).await.unwrap();
                        sqlx::query("INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
                            VALUES($1,'fixture-review',1,$2,'fixture-manifest','human_approval',$3,statement_timestamp())
                            ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                            .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    "triage" => {
                        let triage = args["triage_id"].as_str();
                        sqlx::query("INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                            VALUES('fixture-orchestrator',1,'codex',1,'active') ON CONFLICT DO NOTHING")
                            .execute(db).await.unwrap();
                        sqlx::query("INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,
                            session_id,authorization_generation,state) VALUES($1,'fixture-orchestration',1,$2,'fixture-orchestrator',1,$3)")
                            .bind(project).bind(triage).bind(state).execute(db).await.unwrap();
                    }
                    "source" => {
                        sqlx::query("INSERT INTO checklist.workflow_records(project_id,id,revision,task_id,family,state,details)
                            VALUES($1,'fixture-source',1,$2,'source_execution',$3,'{}') ON CONFLICT (id) DO UPDATE SET state=excluded.state")
                            .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    "attachment" => {
                        sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability)
                            VALUES($1,'fixture-attachment',1,$2,'fixture.bin','managed',$3)")
                            .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                    }
                    _ => panic!("unknown guard fixture"),
                }
            }
            "fixture_scale" => {
                let count = args["count"].as_i64().unwrap() as i32;
                let ids = insert_tickets(
                    self,
                    project.unwrap(),
                    args["epic_id"].as_str().unwrap(),
                    args["status_id"].as_str().unwrap(),
                    count,
                )
                .await;
                let selection = args["selection"].as_u64().unwrap_or(count as u64) as usize;
                let tasks = task_selection(&ids[..selection], 1);
                let undo = task_selection(&ids[..selection], 2);
                let revisions: Map<_, _> = ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| {
                        (
                            id.clone(),
                            json!(if i < selection {
                                args["selection_revision"].as_i64().unwrap_or(1)
                            } else {
                                1
                            }),
                        )
                    })
                    .collect();
                return json!({"ids":ids,"tasks":tasks,"undo":undo,"revisions":revisions});
            }
            "fixture_clock" => return json!({"head":event_head(self).await}),
            "fixture_history" => {
                let rows: Vec<(String,Option<String>,Value)> = sqlx::query_as(
                    "SELECT kind,entity_id::text,payload::jsonb FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
                ).bind(project).bind(args["after"].as_i64()).fetch_all(db).await.unwrap();
                let rows = rows
                    .into_iter()
                    .map(|(kind, entity, data)| history_row(&kind, entity.as_deref(), &data, args))
                    .collect::<Vec<_>>();
                return json!({"rows":rows});
            }
            "fixture_concurrent" => {
                let mut writer = db.begin().await.unwrap();
                sqlx::query(
                    "INSERT INTO checklist.workflow_records(id,family,revision,details)
                    VALUES($1,'fixture_ref',1,$2)",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(json!({"nested":{"target":args["epic_id"]}}))
                .execute(&mut *writer)
                .await
                .unwrap();
                let call=self.signed("epic_delete",&json!({"project_id":project,"epic_id":args["epic_id"],"expected_revision":1})).await;
                let id = self.accept(call).await;
                let operation = self.finish(&id);
                tokio::pin!(operation);
                let waiting = tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_catalog.pg_stat_activity
                            WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT index_ready%')")
                            .fetch_one(db).await.unwrap();
                        if blocked {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                });
                tokio::select! {
                    wait = waiting => assert!(wait.is_ok(), "delete did not contend for the writer's reference lock"),
                    result = &mut operation => panic!("operation ended before reaching lock: {result}"),
                }
                writer.commit().await.unwrap();
                let result = operation.await;
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM checklist.epics WHERE project_id=$1 AND id=$2)",
                )
                .bind(project)
                .bind(args["epic_id"].as_str())
                .fetch_one(db)
                .await
                .unwrap();
                return json!({"deletion":result["error"]["code"],"still_exists":exists});
            }
            _ => panic!("unknown fixture operation"),
        }
        json!({})
    }
}

pub async fn run(name: &str, script: &str) -> Value {
    let server = Server::start().await;
    let steps: Vec<Value> = serde_json::from_str(script).unwrap();
    let mut bindings = HashMap::new();
    let mut result = Map::new();
    for step in steps {
        let id = step["id"].as_str().unwrap();
        let method = step["method"].as_str().unwrap();
        let args = expand(&step["parameters"], &bindings);
        let reply = if step["caller"] == "worker" {
            server.worker_call(method, &args).await
        } else {
            server.invoke(method, &args).await
        };
        if let Some(code) = step["code"].as_str() {
            assert_eq!(reply["error"]["code"], code, "3A {name}/{id}: {reply}");
            let mut error = json!({"code":code});
            if let Some(expected) = step.get("details") {
                let details = &reply["error"]["details"];
                assert_eq!(
                    details,
                    &expand(expected, &bindings),
                    "3A {name}/{id} details"
                );
                error["details"] = normalize(details, expected, &bindings);
            }
            result.insert(id.to_owned(), error);
            continue;
        }
        assert!(reply.get("error").is_none(), "3A {name}/{id}: {reply}");
        let mut observed = reply["data"].clone();
        assert!(observed.is_object(), "3A {name}/{id} has no result object");
        if let Some(id) = reply.get("command_id") {
            observed["command_id"] = id.clone();
        }
        if let Some(values) = step["bind"].as_object() {
            for (name, path) in values {
                let value = select(&observed, &parts(path.as_str().unwrap()));
                assert!(!value.is_null(), "3A {id}: missing binding {name}");
                assert!(
                    bindings.insert(name.clone(), value).is_none(),
                    "duplicate 3A fixture binding: {name}"
                );
            }
        }
        if let Some(paths) = step["compare"].as_array() {
            result.insert(
                id.to_owned(),
                json!(
                    paths
                        .iter()
                        .map(|path| select(&observed, &parts(path.as_str().unwrap())))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if let Some(observations) = step["observe"].as_array() {
            let values = json!(
                observations
                    .iter()
                    .map(|path| select(&observed, &parts(path.as_str().unwrap())))
                    .collect::<Vec<_>>()
            );
            assert_eq!(values, expand(&step["expect"], &bindings), "3A {name}/{id}");
            result.insert(
                id.to_owned(),
                normalize(&values, &step["expect"], &bindings),
            );
        }
    }
    Value::Object(result)
}

fn normalize(value: &Value, template: &Value, bindings: &HashMap<String, Value>) -> Value {
    if let Some(name) = template["$ref"].as_str() {
        assert_eq!(&bindings[name], value);
        return template.clone();
    }
    match (value, template) {
        (Value::Array(items), Value::Array(wanted)) => Value::Array(
            items
                .iter()
                .zip(wanted)
                .map(|(actual, template)| normalize(actual, template, bindings))
                .collect(),
        ),
        (Value::Object(items), Value::Object(wanted)) => Value::Object(
            items
                .iter()
                .map(|(key, value)| (key.clone(), normalize(value, &wanted[key], bindings)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn expand(value: &Value, bindings: &HashMap<String, Value>) -> Value {
    match value {
        Value::Object(fields) if fields.len() == 1 && fields.contains_key("$ref") => {
            bindings[fields["$ref"].as_str().unwrap()].clone()
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    let key = key.strip_prefix("$key:").map_or_else(
                        || key.clone(),
                        |key| bindings[key].as_str().unwrap().to_owned(),
                    );
                    (key, expand(value, bindings))
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(|v| expand(v, bindings)).collect()),
        other => other.clone(),
    }
}

fn parts(path: &str) -> Vec<&str> {
    path.trim_start_matches('/').split('/').collect()
}

fn select(value: &Value, parts: &[&str]) -> Value {
    let Some((field, tail)) = parts.split_first() else {
        return value.clone();
    };
    if let Some(array) = value.as_array() {
        if *field == "*" {
            return json!(
                array
                    .iter()
                    .map(|value| select(value, tail))
                    .collect::<Vec<_>>()
            );
        }
        if let Ok(index) = field.parse::<usize>() {
            return select(&value[index], tail);
        }
    }
    select(&value[*field], tail)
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

pub async fn epic_delete_resets_event_cursor() {
    use crate::identity_fixture::OWNER_PRINCIPAL;
    use checklist_store::{
        Error,
        admission::{Access, Authorize, Caller, IssuerKind, Scope},
    };

    struct FixtureEvents;
    impl Authorize for FixtureEvents {
        async fn authorize(
            &self,
            _: &mut sqlx::PgConnection,
            caller: Caller<'_>,
            scope: Scope<'_>,
            access: Access<'_>,
        ) -> Result<(), Error> {
            assert_eq!(caller.principal(), OWNER_PRINCIPAL);
            assert_eq!((scope, access), (Scope::Installation, Access::Events));
            Ok(())
        }
    }

    let server = Server::start().await;
    let store = &server.fixture.store;
    let owner = &server.fixture.owner;
    let (authority_epoch, initial_floor): (i64, i64) =
        sqlx::query_as("SELECT authority_epoch, event_floor FROM checklist.installation")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap();
    let caller = Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: &owner.issuer_id,
        kind: IssuerKind::OwnerDevice,
        generation: owner.issuer_generation.parse().unwrap(),
        authority_epoch,
    };
    let scope = Scope::Installation;

    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Cursor fixture","key_prefix":"CF"}),
        )
        .await;
    let project = project["data"]["id"].as_str().unwrap();
    let (cursor, ()) = store
        .bootstrap_events(caller, scope, &FixtureEvents, async |_| Ok(()))
        .await
        .unwrap();
    let epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":project,"name":"Remove"}),
        )
        .await;
    let epic = epic["data"]["id"].as_str().unwrap();
    let kept = server
        .invoke("epic_create", &json!({"project_id":project,"name":"Keep"}))
        .await;
    let kept = kept["data"]["id"].as_str().unwrap();

    let mut args = json!({"project_id":project,"epic_id":epic,"expected_revision":2});
    let refused = server.invoke("epic_delete", &args).await;
    assert_eq!(refused["error"]["code"], "REVISION_CONFLICT");
    let page = store
        .read_events(caller, scope, cursor, &FixtureEvents, |_| true)
        .await
        .expect("refused deletion keeps the cursor valid");
    assert!(page.caught_up);
    assert_eq!(
        page.changes
            .iter()
            .map(|change| change.entity_id.as_deref())
            .collect::<Vec<_>>(),
        [Some(epic), Some(kept)]
    );

    args["expected_revision"] = json!(1);
    let deleted = server.invoke("epic_delete", &args).await;
    assert_eq!(deleted["data"]["deleted"], true, "{deleted}");
    let error = store
        .read_events(caller, scope, cursor, &FixtureEvents, |_| true)
        .await
        .expect_err("deletion left a hole after this cursor");
    assert_eq!(error.code(), "CURSOR_RESET");
    let floor: i64 = sqlx::query_scalar("SELECT event_floor FROM checklist.installation")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    assert_eq!(floor, initial_floor);
}

pub async fn event_page_boundaries() {
    let server = Server::start().await;
    let (project, _, status, ids) = seed_tickets(&server, 200).await;
    let epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":project,"name":"Destination"}),
        )
        .await;
    let epic = &epic["data"]["id"];
    let db = &server.fixture.pool;
    for count in [99, 100, 200] {
        let revisions: Vec<i64> = sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
        ).bind(project.as_str()).fetch_all(db).await.unwrap();
        let tasks: Vec<_> = ids
            .iter()
            .zip(revisions)
            .take(count)
            .map(|(id, revision)| json!({"task_id":id,"expected_revision":revision}))
            .collect();
        let head = event_head(&server).await;
        let result = server.invoke("task_bulk_edit", &json!({"project_id":project,"tasks":tasks,
            "preview":false,"changes":{"kind":"status","action":"defer","reason":"Fixture page boundary"}})).await;
        assert_eq!(result["data"]["affected_count"], count, "{result}");
        let history: Vec<(i64,String, Option<String>)> = sqlx::query_as(
            "SELECT seq,kind,entity_id::text FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
        ).bind(project.as_str()).bind(head).fetch_all(db).await.unwrap();
        assert_eq!(history.len(), count * 2 + 1);
        for (index, rows) in history[..count * 2].chunks_exact(2).enumerate() {
            assert_eq!(
                rows[0],
                (
                    head + 2 * index as i64 + 1,
                    "task_transitioned".into(),
                    Some(ids[index].clone())
                )
            );
            assert_eq!(
                rows[1],
                (
                    head + 2 * index as i64 + 2,
                    "task_bulk_changed".into(),
                    Some(ids[index].clone())
                )
            );
        }
        assert_eq!(
            history.last().unwrap(),
            &(head + 2 * count as i64 + 1, "task_bulk_edit".into(), None)
        );
    }
    let revisions: Vec<i64> = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    )
    .bind(project.as_str())
    .fetch_all(db)
    .await
    .unwrap();
    let selection = |delta: i64| {
        ids.iter()
            .zip(&revisions)
            .take(100)
            .map(|(id, revision)| json!({"task_id":id,"expected_revision":revision+delta}))
            .collect::<Vec<_>>()
    };
    let original = event_head(&server).await;
    let moved = server
        .invoke(
            "task_bulk_edit",
            &json!({"project_id":project,"tasks":selection(0),
        "preview":false,"changes":{"kind":"epic","epic_id":epic}}),
        )
        .await;
    assert_eq!(moved["data"]["affected_count"], 100, "{moved}");
    let undone = server
        .invoke(
            "task_bulk_undo",
            &json!({"project_id":project,"tasks":selection(1),
        "original_command_id":moved["command_id"],"preview":false}),
        )
        .await;
    assert_eq!(undone["data"]["affected_count"], 100, "{undone}");
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
    )
    .bind(project.as_str())
    .bind(original)
    .fetch_all(db)
    .await
    .unwrap();
    let expected: Vec<&str> = [
        "epic_task_moved_out",
        "epic_member_move",
        "task_bulk_changed",
    ]
    .repeat(100)
    .into_iter()
    .chain(["task_bulk_edit"])
    .chain(
        [
            "epic_task_moved_out",
            "epic_member_move",
            "task_bulk_undone",
        ]
        .repeat(100),
    )
    .chain(["task_bulk_undo"])
    .collect();
    assert_eq!(kinds, expected);

    // Reject member 101's ordinary event, after the first 200 inserts.
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.fixture_fail_late_event() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.kind='task_transitioned' AND NEW.entity_id =
          (SELECT id FROM checklist.tickets WHERE project_id=NEW.project_id AND key='SF-101')
        THEN RAISE EXCEPTION 'fixture rejects second event page'; END IF; RETURN NEW; END; $$;
        CREATE TRIGGER fixture_fail_late_event BEFORE INSERT ON checklist.events
        FOR EACH ROW EXECUTE FUNCTION checklist.fixture_fail_late_event();",
    )
    .execute(db)
    .await
    .unwrap();
    let before = event_head(&server).await;
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.event_ids")
        .fetch_one(db)
        .await
        .unwrap();
    let revisions: Vec<(String,i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    ).bind(project.as_str()).fetch_all(db).await.unwrap();
    let tasks: Vec<_> = revisions
        .iter()
        .map(|(id, rev)| json!({"task_id":id,"expected_revision":rev}))
        .collect();
    let failed = server
        .invoke(
            "task_bulk_edit",
            &json!({"project_id":project,"tasks":tasks,
        "preview":false,"changes":{"kind":"status","action":"queue","reason":"Atomic rollback"}}),
        )
        .await;
    assert_eq!(failed["error"]["code"], "STORE_UNAVAILABLE", "{failed}");
    assert_eq!(event_head(&server).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.event_ids")
            .fetch_one(db)
            .await
            .unwrap(),
        reserved
    );
    let after: Vec<(String,i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.tickets WHERE project_id=$1 ORDER BY storage_order",
    ).bind(project.as_str()).fetch_all(db).await.unwrap();
    assert_eq!(after, revisions);
    assert!(status.is_string());
}

pub async fn remap_boundaries() {
    let server = Server::start().await;
    for count in [199, 200, 1500] {
        let (project, _, source, ids) = seed_tickets(&server, count).await;
        let target = server
            .invoke(
                "status_create",
                &json!({"project_id":project,"name":"Replacement","category":"queued"}),
            )
            .await;
        let mut args = json!({"project_id":project,"status_id":source,"remap_target_status_id":target["data"]["id"],"expected_revision":1,
            "expected_task_revisions": ids.iter().map(|id| (id.clone(),json!(1))).collect::<Map<_,_>>()});
        let last = ids.last().unwrap();
        let head = event_head(&server).await;
        if count == 1500 {
            args["expected_task_revisions"]
                .as_object_mut()
                .unwrap()
                .remove(last);
            let omitted = server.invoke("status_retire", &args).await;
            assert_eq!(omitted["error"]["code"], "REVISION_CONFLICT");
            args["expected_task_revisions"][last] = json!(2);
            let stale = server.invoke("status_retire", &args).await;
            assert_eq!(stale["error"]["code"], "REVISION_CONFLICT");
            assert_eq!(stale["error"]["details"], json!({"current_revision":1}));
            args["expected_task_revisions"][last] = json!(1);
            let call = server.signed("status_retire", &args).await;
            let pending = server.accept(call).await;
            let db = &server.fixture.pool;
            sqlx::query(
                "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
                VALUES($1,'fixture-late-claim',1,$2,'implement','active')",
            )
            .bind(project.as_str())
            .bind(last)
            .execute(db)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE checklist.tickets SET active_attempt_id='fixture-late-claim'
                WHERE project_id=$1 AND id=$2",
            )
            .bind(project.as_str())
            .bind(last)
            .execute(db)
            .await
            .unwrap();
            let claim = server.finish(&pending).await;
            assert_eq!(claim["error"]["code"], "CLAIM_CONFLICT");
            assert_eq!(event_head(&server).await, head);
            let untouched: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND status_id=$2 AND revision=1",
            ).bind(project.as_str()).bind(source.as_str()).fetch_one(db).await.unwrap();
            assert_eq!(untouched, 1500);
            sqlx::query(
                "UPDATE checklist.tickets SET active_attempt_id=NULL WHERE project_id=$1 AND id=$2",
            )
            .bind(project.as_str())
            .bind(last)
            .execute(db)
            .await
            .unwrap();
            sqlx::query("UPDATE checklist.attempts SET state='released' WHERE project_id=$1 AND id='fixture-late-claim'")
                .bind(project.as_str()).execute(db).await.unwrap();
        }
        let result = server.invoke("status_retire", &args).await;
        assert_eq!(result["data"]["retired"], true, "{result}");
        let history: Vec<String> = sqlx::query_scalar(
            "SELECT entity_id::text FROM checklist.events WHERE project_id=$1 AND seq>$2 AND kind='status_remapped' ORDER BY seq",
        ).bind(project.as_str()).bind(head).fetch_all(&server.fixture.pool).await.unwrap();
        assert_eq!(history, ids);
        assert_eq!(event_head(&server).await, head + i64::from(count) + 1);
    }
}

pub async fn measure_project_writes() {
    let mode = std::env::var("CHECKLIST_3A_MEASUREMENT").unwrap_or_else(|_| "bulk".into());
    let server = Server::start().await;
    let (project, _, status, ids) = seed_tickets(&server, 1500).await;
    if mode == "remap" {
        let target = server
            .invoke(
                "status_create",
                &json!({
                    "project_id":project,"name":"Replacement","category":"queued",
                }),
            )
            .await;
        let revisions: Map<_, _> = ids.into_iter().map(|id| (id, json!(1))).collect();
        let started = std::time::Instant::now();
        let result = server.invoke("status_retire", &json!({
            "project_id":project,"status_id":status,"expected_revision":1,
            "remap_target_status_id":target["data"]["id"],"expected_task_revisions":revisions,
        })).await;
        assert_eq!(result["data"]["retired"], true, "{result}");
        println!("1500 member remap end-to-end: {:?}", started.elapsed());
    } else {
        let batch = match mode.as_str() {
            "bulk" => 200,
            "compare" => 50,
            _ => panic!("unknown benchmark"),
        };
        let tag = server
            .invoke(
                "tag_create",
                &json!({"project_id":project,"name":"Benchmark"}),
            )
            .await;
        let tag = &tag["data"]["id"];
        assert!(tag.is_string());
        let mut total = Duration::ZERO;
        let mut holds = Vec::new();
        for (index, chunk) in ids.chunks(batch).enumerate() {
            let tasks = task_selection(chunk, 1);
            let args = json!({"project_id":project,"tasks":tasks,"preview":false,"changes":{"kind":"tags","add":[tag]}});
            let send = server.signed("task_bulk_edit", &args).await;
            let mut observation = server.fixture.pool.acquire().await.unwrap();
            let start = std::time::Instant::now();
            let (result, hold) = tokio::join!(send.send(), async {
                let until = start + Duration::from_secs(10);
                loop {
                    let attempt = sqlx::query_scalar::<_, String>("SELECT project_id::text FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE NOWAIT")
                        .bind(project.as_str()).fetch_one(&mut *observation).await;
                    match attempt {
                        Ok(_) if std::time::Instant::now() < until => {
                            tokio::time::sleep(Duration::from_millis(3)).await
                        }
                        Err(error)
                            if error.as_database_error().and_then(|e| e.code()).as_deref()
                                == Some("55P03") =>
                        {
                            break;
                        }
                        value => panic!("could not observe work fence: {value:?}"),
                    }
                }
                let locked = std::time::Instant::now();
                sqlx::query("SELECT project_id FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE")
                    .bind(project.as_str()).execute(&mut *observation).await.unwrap();
                locked.elapsed()
            });
            let result: Value =
                serde_json::from_slice(&result.unwrap().bytes().await.unwrap()).unwrap();
            assert_eq!(result["data"]["affected_count"], chunk.len(), "{result}");
            let elapsed = start.elapsed();
            total += elapsed;
            holds.push(hold);
            if mode == "bulk" {
                println!(
                    "bulk batch {}: {elapsed:?}; observed project fence hold {hold:?}",
                    index + 1
                );
            }
        }
        holds.sort_unstable();
        println!(
            "1500 bulk members across {} commands: {total:?}; median observed project fence hold {:?}",
            holds.len(),
            holds[holds.len() / 2]
        );
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(peak) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        println!("Rust fixture process peak RSS {peak}");
    }
}

pub async fn authority_and_conditionals() {
    let server = Server::start().await;
    let primary = server
        .invoke(
            "project_create",
            &json!({"name":"Scope fixture","key_prefix":"SC"}),
        )
        .await;
    let foreign = server
        .invoke(
            "project_create",
            &json!({"name":"Foreign fixture","key_prefix":"FO"}),
        )
        .await;
    let p = primary["data"]["id"].as_str().unwrap();
    let other = foreign["data"]["id"].as_str().unwrap();
    let epic = server
        .invoke("epic_create", &json!({"project_id":p,"name":"First epic"}))
        .await;
    let other_epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":other,"name":"Second epic"}),
        )
        .await;
    let ticket = server
        .invoke(
            "task_create",
            &json!({"project_id":p,"epic_id":epic["data"]["id"],"title":"First ticket"}),
        )
        .await;
    let other_ticket = server
        .invoke(
            "task_create",
            &json!({"project_id":other,"epic_id":other_epic["data"]["id"],"title":"Second ticket"}),
        )
        .await;
    let ticket = ticket["data"]["id"].as_str().unwrap();
    let other_ticket = other_ticket["data"]["id"].as_str().unwrap();
    let read = server.read("task_get", &json!({"project_id":p,"task_id":ticket}));
    let read_foreign = server.read(
        "task_get",
        &json!({"project_id":other,"task_id":other_ticket}),
    );
    let read_foreign = read_foreign.send().await.unwrap();
    let foreign_tag = read_foreign
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap();
    let current_read = read.send().await.unwrap();
    let tag = current_read
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap();
    let patch = json!({"title":"Refined ticket"});
    let cross = server
        .invoke(
            "task_edit",
            &json!({"project_id":p,"task_id":ticket,
        "expected_revision":1,"if_match":foreign_tag,"patch":patch}),
        )
        .await;
    assert_eq!(cross["error"]["code"], "REVISION_CONFLICT");
    let applied = server
        .invoke(
            "task_edit",
            &json!({"project_id":p,"task_id":ticket,
        "expected_revision":1,"if_match":tag,"patch":patch}),
        )
        .await;
    assert_eq!(applied["data"]["revision"], 2, "{applied}");
    let same_revision = server
        .read("task_get", &json!({"project_id":p,"task_id":ticket}))
        .header("if-none-match", tag)
        .send()
        .await
        .unwrap();
    assert_eq!(same_revision.status(), StatusCode::OK);
    assert_ne!(same_revision.headers().get("etag").unwrap(), tag);

    server.enroll_worker(p).await;
    let worker = server.worker.get().unwrap();
    let worker_read = server
        .read_as("project_list", &json!({}), &worker.access_token)
        .send()
        .await
        .unwrap();
    let worker_read: Value = serde_json::from_slice(&worker_read.bytes().await.unwrap()).unwrap();
    assert_eq!(worker_read["data"]["projects"].as_array().unwrap().len(), 1);
    let named = server
        .read_as("task_list", &json!({"project_id":p}), &worker.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(named.status(), StatusCode::OK);
    let refused = server
        .read_as(
            "task_list",
            &json!({"project_id":other}),
            &worker.access_token,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let status = server
        .worker_call(
            "status_create",
            &json!({"project_id":p,"name":"Agent parked","category":"parked"}),
        )
        .await;
    assert_eq!(status["data"]["name"], "Agent parked", "{status}");
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
        VALUES($1,'active-for-context',1,$2,'implement','active')",
    )
    .bind(p)
    .bind(ticket)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id='active-for-context',
        status_id=(SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active')
        WHERE project_id=$1 AND id=$2",
    )
    .bind(p)
    .bind(ticket)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    let before = event_head(&server).await;
    let context = json!({"project_id":p,"expected_revision":2,"brief":"New owner context"});
    let attempted = server.invoke("project_edit", &context).await;
    assert_eq!(attempted["error"]["code"], "CONTEXT_CHANGE_UNAVAILABLE");
    assert_eq!(attempted["error"]["details"], json!({"field":"brief"}));
    let attempted = server
        .worker_call(
            "project_edit",
            &json!({"project_id":p,"expected_revision":2,
        "pinned_decisions":["Agent context"]}),
        )
        .await;
    assert_eq!(attempted["error"]["code"], "CONTEXT_CHANGE_UNAVAILABLE");
    assert_eq!(
        attempted["error"]["details"],
        json!({"field":"pinned_decisions"})
    );
    assert_eq!(event_head(&server).await, before);
    let preserved: (i64,i64,bool) = sqlx::query_as(
        "SELECT revision::bigint,context_revision::bigint,details ? 'brief' OR details ? 'pinned_decisions'
         FROM checklist.projects WHERE id=$1",
    ).bind(p).fetch_one(&server.fixture.pool).await.unwrap();
    assert_eq!(preserved, (2, 1, false));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    let refused = server
        .worker_call("project_create", &json!({"name":"Forbidden project"}))
        .await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.projects")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap(),
        count
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.project_grants")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap(),
        grants
    );
    let switch = server
        .invoke(
            "project_settings_save",
            &json!({
                "project_id":p,"expected_revision":2,"policy":{"agent_rule_changes":"owner_only"}
            }),
        )
        .await;
    assert_eq!(
        switch["data"]["policy"]["agent_rule_changes"], "owner_only",
        "{switch}"
    );
    let refused = server
        .worker_call(
            "status_create",
            &json!({"project_id":p,"name":"Refused status","category":"parked"}),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "HUMAN_CHANNEL_REQUIRED",
        "{refused}"
    );
}
