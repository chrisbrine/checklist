use crate::identity_fixture::{
    Fixture, Key, Signed, machine_approval, native_binding, pair, sign_command,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::{
    identity::{Audience, BrokerBinding, EnrollmentPurpose, KeyPurpose, Permission, encode_secret},
    triages::WorkEvent,
};
use checklist_store::{
    Error,
    admission::{
        Admission, CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
    },
    identity::{AgentAction, Credentials},
    projects::ReadError,
    triages::{
        self, SessionAuthorityChange, WorkAttribution, lock_session_work,
        reconcile_session_authority, reconcile_work,
    },
};
use reqwest::Client;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

struct Server {
    fixture: Fixture,
    client: Client,
    projects: String,
    project: String,
    app: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.app.abort();
    }
}

impl Server {
    async fn start() -> Arc<Self> {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        fn response(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }
        async fn listen(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
            let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let url = format!("http://{}", socket.local_addr().unwrap());
            let app = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
            (url, app)
        }
        let (projects, project_app) = listen(checklist_api::projects::router(
            fixture.service.clone(),
            response,
        ))
        .await;
        let mut server = Self {
            fixture,
            projects,
            project: String::new(),
            app: project_app,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap(),
        };
        let project = server
            .owner(
                "project_create",
                json!({"name":"Triage fixture","key_prefix":"TF"}),
            )
            .await;
        server.project = id(&project).into();
        Arc::new(server)
    }

    async fn project_response(&self, method: &str, args: &Value) -> Value {
        let project = (method != "project_create").then_some(self.project.as_str());
        let mut wire = args.clone();
        if let Some(project) = project {
            wire["project_id"] = json!(project);
        }
        let signed = sign_command(&self.fixture, method, project, args).await;
        let mutation = signed.mutation();
        send(
            self.client
                .post(format!("{}/v1/commands/{method}", self.projects))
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
                .body(serde_json::to_vec(&wire).unwrap()),
        )
        .await
    }

    fn binding(&self, caller: &Credentials) -> Value {
        // The component gate supplies a fixed binding. 3I owns HTTP read authorization
        // and the scoped binding used in the assembled validators.
        json!([
            self.fixture.store.identity().incarnation,
            self.project,
            caller.issuer_id,
            caller.issuer_generation
        ])
    }

    async fn admission(&self, caller: &Credentials) -> Admission {
        self.fixture
            .service
            .mint(&caller.access_token, Audience::Agent)
            .await
            .unwrap()
    }

    async fn agent_command(
        &self,
        method: &'static str,
        args: &Value,
        caller: &Credentials,
        admission: &Admission,
    ) -> Value {
        let action = AgentAction {
            method,
            capability: method,
            role: if method == "triage_orchestrate" {
                "orchestrator"
            } else {
                "worker"
            },
            permission: Permission::Write,
        };
        let binding = self.binding(caller);
        let command_id = admission.command_id.to_string();
        let receipt = self
            .fixture
            .service
            .submit_agent(
                &caller.access_token,
                &self.project,
                action,
                &command_id,
                Some(admission.proof()),
                args,
                async |db| {
                    let attribution = WorkAttribution {
                        principal: &caller.issuer_id,
                        session: Some((
                            &caller.issuer_id,
                            caller.issuer_generation.parse().unwrap(),
                        )),
                        owner_proof: None,
                    };
                    component_receipt(
                        triages::command(
                            db,
                            method,
                            &self.project,
                            args,
                            &binding,
                            attribution,
                            &command_id,
                        )
                        .await,
                    )
                },
            )
            .await
            .unwrap();
        terminal_wire(receipt)
    }

    async fn signed_triage(&self, method: &str, args: &Value, signed: &Signed) -> Value {
        let project = &self.project;
        let binding = self.binding(&self.fixture.owner);
        let command_id = signed.mutation().command_id;
        let receipt = self
            .fixture
            .service
            .submit_owner(
                &self.fixture.owner.access_token,
                signed.command(method, Some(project), args),
                |db, proof| {
                    let (method, project, args, binding, command_id) = (
                        method.to_owned(),
                        project.clone(),
                        args.clone(),
                        binding.clone(),
                        command_id.to_owned(),
                    );
                    Box::pin(async move {
                        let attribution = WorkAttribution {
                            principal: proof.principal(),
                            session: None,
                            owner_proof: Some(proof.proof_id()),
                        };
                        component_receipt(
                            triages::command(
                                db,
                                &method,
                                &project,
                                &args,
                                &binding,
                                attribution,
                                &command_id,
                            )
                            .await,
                        )
                    })
                },
            )
            .await
            .unwrap();
        terminal_wire(receipt)
    }

    async fn response(
        &self,
        method: &'static str,
        args: Value,
        caller: Option<&Credentials>,
    ) -> Value {
        if !checklist_api::triages::COMMANDS.contains(&method) && method != "group_membership" {
            assert!(caller.is_none());
            return self.project_response(method, &args).await;
        }
        if let Some(caller) = caller {
            let admission = self.admission(caller).await;
            self.agent_command(method, &args, caller, &admission).await
        } else {
            let signed = sign_command(&self.fixture, method, Some(&self.project), &args).await;
            self.signed_triage(method, &args, &signed).await
        }
    }

    async fn owner(&self, method: &'static str, args: Value) -> Value {
        data(self.response(method, args, None).await)
    }

    async fn list(&self, group: &Value) -> Value {
        let mut db = self.fixture.pool.acquire().await.unwrap();
        triages::list(
            &mut db,
            &self.project,
            &json!({"triage_id":id(group)}),
            &self.binding(&self.fixture.owner),
        )
        .await
        .unwrap()
        .data["groups"][0]
            .clone()
    }

    async fn task(&self, title: &str, epic: &Value) -> Value {
        self.owner(
            "task_create",
            json!({"title":title,"brief":"Synthetic","epic_id":id(epic)}),
        )
        .await
    }

    async fn task_now(&self, task: &Value) -> Value {
        data(
            send(
                self.client
                    .get(format!(
                        "{}/v1/projects/{}/tickets/{}",
                        self.projects,
                        self.project,
                        id(task)
                    ))
                    .bearer_auth(&self.fixture.owner.access_token),
            )
            .await,
        )
    }

    async fn epic(&self, name: &str) -> Value {
        self.owner("epic_create", json!({"name":name})).await
    }

    async fn plan(&self, name: &str) -> Value {
        self.owner(
            "triage_create",
            json!({"name":name,"purpose":"Fixture","phase":"review"}),
        )
        .await
    }

    async fn change(
        &self,
        group: &Value,
        task: &Value,
        action: &str,
        agent: Option<&Credentials>,
    ) -> Value {
        let group = self.list(group).await;
        self.response("group_membership", member_args(&group, task, action), agent)
            .await
    }

    async fn work(
        &self,
        task: &Value,
        event: WorkEvent<'_>,
        caller: Option<&Credentials>,
        status: Option<&str>,
    ) -> Option<String> {
        let mut txn = self.fixture.pool.begin().await.unwrap();
        let actor = caller.map(|actor| {
            (
                actor.issuer_id.as_str(),
                actor.issuer_generation.parse().unwrap(),
            )
        });
        checklist_store::projects::lock_project_work(&mut txn, &self.project)
            .await
            .unwrap();
        if let Some(category) = status {
            sqlx::query("UPDATE checklist.tickets t SET status_id=s.id,revision=t.revision+1 FROM checklist.statuses s
                WHERE t.project_id=$1 AND t.id=$2 AND s.project_id=t.project_id AND s.category=$3")
                .bind(&self.project).bind(id(task)).bind(category).execute(&mut *txn).await.unwrap();
        }
        let (pin, events) = reconcile_work(
            &mut txn,
            &self.project,
            id(task),
            event,
            WorkAttribution {
                principal: actor.map(|(id, _)| id).unwrap_or("fixture-work"),
                session: actor,
                owner_proof: None,
            },
        )
        .await
        .unwrap();
        assert!(
            pin.is_none()
                || events
                    .iter()
                    .any(|event| event.kind == "triage_return_recorded")
        );
        txn.commit().await.unwrap();
        pin
    }

    async fn machine(&self) -> (Key, Credentials, BrokerBinding) {
        let key = Key::new();
        let target = key.target("fixture-3b-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        let mut binding = native_binding();
        binding.capabilities = checklist_api::triages::COMMANDS
            .iter()
            .copied()
            .chain(["triage_list", "group_membership"])
            .map(str::to_owned)
            .collect();
        approval.workspaces[0].project_id = self.project.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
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
        (key, machine, binding)
    }

    async fn enroll(
        &self,
        key: &Key,
        machine: &Credentials,
        binding: &BrokerBinding,
        conversation: &str,
    ) -> Credentials {
        let mut binding = binding.clone();
        binding.conversation = conversation.into();
        self.fixture.agent(key, machine, &binding).await
    }

    async fn start_triage(&self, agent: &Credentials, name: &str) -> Value {
        data(
            self.response(
                "triage_orchestrate",
                json!({"name":name,"action":"start"}),
                Some(agent),
            )
            .await,
        )
    }
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("entity ID")
}

fn member_args(group: &Value, task: &Value, action: &str) -> Value {
    json!({"group_id":id(group),"task_id":id(task),"expected_revision":group["revision"],"action":action})
}

fn orchestration_args(group: &Value, action: &str) -> Value {
    json!({"triage_id":id(group),"expected_revision":group["revision"],"action":action,"reason":"Fixture coordination"})
}

fn transition_args(group: &Value, tasks: &[&Value], action: &str) -> Value {
    let revisions: serde_json::Map<_, _> = tasks
        .iter()
        .map(|task| (id(task).to_owned(), task["revision"].clone()))
        .collect();
    json!({"triage_id":id(group),"expected_revision":group["revision"],"expected_member_revisions":revisions,"action":action})
}

async fn send(request: reqwest::RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

fn component_receipt(
    result: Result<TransactionWork<Value>, ReadError>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    match result {
        Ok(result) => Ok(TransactionWork {
            outcome: CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(
                result.outcome,
            ))),
            events: result.events,
            wake_jobs: result.wake_jobs,
            protected_refcount: result.protected_refcount,
        }),
        Err(ReadError::Rule(code, details)) => Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            },
        ))),
        Err(ReadError::Auth(error)) => Err(error.into()),
    }
}

fn terminal_wire(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => {
            json!({"data":value,"command_id":receipt.command_id})
        }
        ReceiptOutcome::Terminal(Terminal::Failure {
            code,
            body: Some(ReceiptBody::Inline(details)),
        }) => {
            json!({"command_id":receipt.command_id,"error":{"code":code,"details":details}})
        }
        _ => panic!("expected an inline fixture result"),
    }
}

fn data(wire: Value) -> Value {
    assert!(
        wire.get("data").is_some(),
        "expected a successful response: {wire}"
    );
    wire["data"].clone()
}

fn code(wire: &Value) -> Value {
    wire["error"]["code"].clone()
}

pub async fn membership() -> Value {
    let server = Server::start().await;
    let epic = server.epic("Stable Epic").await;
    let other_epic = server.epic("Other Epic").await;
    let x = server.task("Implementation", &epic).await;
    let y = server.task("Unattached control", &other_epic).await;
    let plan = server.plan("Plan").await;
    let (key, machine, binding) = server.machine().await;
    let a = server
        .enroll(&key, &machine, &binding, "implementation")
        .await;
    let b = server.enroll(&key, &machine, &binding, "review").await;
    let helper = server.enroll(&key, &machine, &binding, "helper").await;
    let i = server.start_triage(&a, "Implement").await;
    let r = server.start_triage(&b, "Review").await;
    data(server.change(&plan, &x, "add", None).await);
    server
        .work(&x, WorkEvent::Claim { review: false }, Some(&helper), None)
        .await;
    let plan_after_helper = server.list(&plan).await;
    data(server.change(&i, &x, "add", Some(&a)).await);
    let foreign_add = code(&server.change(&i, &y, "add", Some(&helper)).await);
    server
        .work(
            &x,
            WorkEvent::Claim { review: false },
            Some(&helper),
            Some("active"),
        )
        .await;
    let helper_retained = server.list(&i).await["task_ids"] == json!([id(&x)]);
    let pin = server
        .work(&x, WorkEvent::Submission, Some(&helper), Some("review"))
        .await;
    let return_recorded = pin.as_deref() == Some(id(&i))
        && server.list(&i).await["members"][0]["return_triage_id"] == id(&i);
    server
        .work(&x, WorkEvent::Claim { review: true }, Some(&b), None)
        .await;
    let review_moved = server.list(&i).await["member_count"] == 0
        && server.list(&r).await["task_ids"] == json!([id(&x)]);
    let review_carried = server.list(&r).await["members"][0]["return_triage_id"] == id(&i);
    server
        .work(
            &x,
            WorkEvent::VerdictReturn {
                return_triage: pin.as_deref(),
            },
            Some(&b),
            Some("queued"),
        )
        .await;
    let returned = server.list(&i).await["task_ids"] == json!([id(&x)])
        && server.list(&r).await["member_count"] == 0;
    server.work(&x, WorkEvent::Status, None, Some("done")).await;
    let done = server.list(&i).await;
    let removed = data(server.change(&i, &y, "add", Some(&a)).await);
    let removed = data(
        server
            .response(
                "group_membership",
                member_args(&removed, &y, "remove"),
                None,
            )
            .await,
    );
    let active_count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.triage_memberships WHERE project_id=$1 AND exited_at IS NULL")
        .bind(&server.project).fetch_one(&server.fixture.pool).await.unwrap();
    json!({
        "plan_claim_exit":plan_after_helper["membership_history"][0]["exit"]["reason"],
        "empty_plan_archived":plan_after_helper["archived"], "foreign_add":foreign_add,
        "helper_retained":helper_retained,"return_recorded":return_recorded,"review_moved":review_moved,
        "review_carried":review_carried,"returned":returned,"done_exit":done["membership_history"][1]["exit"]["reason"],
        "done_members":done["member_count"],"removed_exit":removed["membership_history"][2]["exit"]["reason"],
        "open_intervals":active_count,"stable_epics":server.task_now(&x).await["epic_id"]==id(&epic) &&
            server.task_now(&y).await["epic_id"]==id(&other_epic)
    })
}

pub async fn orchestration() -> Value {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let a = server.enroll(&key, &machine, &binding, "original").await;
    let b = server.enroll(&key, &machine, &binding, "successor").await;
    let group = server.start_triage(&a, "Owned").await;
    let duplicate = code(
        &server
            .response("triage_orchestrate", json!({"action":"start"}), Some(&a))
            .await,
    );
    let e = server.epic("Stable Epic").await;
    let x = server.task("Member", &e).await;
    let group = data(server.change(&group, &x, "add", Some(&a)).await);
    let new = server.enroll(&key, &machine, &binding, "original").await;
    let after = server.list(&group).await;
    let fenced = after["orchestration_connection"] == "recovery_required";
    let rejected_checkpoint = code(
        &server
            .response(
                "triage_orchestrate",
                orchestration_args(&after, "checkpoint"),
                Some(&new),
            )
            .await,
    );
    let duplicate_rebind = code(
        &server
            .response("triage_orchestrate", json!({"action":"start"}), Some(&new))
            .await,
    );
    let group = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&after, "resume"),
                Some(&new),
            )
            .await,
    );
    let rebound = a.issuer_id == new.issuer_id
        && group["orchestrator"]["session_id"] == a.issuer_id
        && group["orchestration_connection"] == "current"
        && group["orchestration"]["resumed_from_orchestration_id"] == after["orchestration"]["id"]
        && group["orchestration"]["id"] != after["orchestration"]["id"];
    let old = group["orchestration"]["id"].clone();
    let taken = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&group, "takeover"),
                Some(&b),
            )
            .await,
    );
    let takeover = taken["orchestrator"]["session_id"] == b.issuer_id
        && taken["orchestration"]["takeover_from_orchestration_id"] == old;
    let old_checkpoint = code(
        &server
            .response(
                "triage_orchestrate",
                orchestration_args(&taken, "checkpoint"),
                Some(&new),
            )
            .await,
    );
    let current = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&taken, "checkpoint"),
                Some(&b),
            )
            .await,
    );
    let finished = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&current, "finish"),
                Some(&b),
            )
            .await,
    );
    let empty = server.start_triage(&b, "Empty").await;
    let archived = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&empty, "finish"),
                None,
            )
            .await,
    );
    json!({"duplicate":duplicate,"verified_rebind":rebound,"duplicate_after_rebind":duplicate_rebind,"fenced_before_resume":fenced,
        "checkpoint_before_resume":rejected_checkpoint,"takeover":takeover,"former_checkpoint":old_checkpoint,"finish_plan":finished["plan"],
        "finish_archived":finished["archived"],"finish_members":finished["member_count"],
        "empty_finish_archived":archived["archived"],"stable_epic":server.task_now(&x).await["epic_id"]==id(&e)})
}

pub async fn transition() -> Value {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let a = server.enroll(&key, &machine, &binding, "transition").await;
    let plan = server.plan("Atomic").await;
    let destination = server.plan("Destination").await;
    let e = server.epic("Stable Epic").await;
    let x = server.task("First", &e).await;
    let y = server.task("Second", &e).await;
    data(server.change(&plan, &x, "add", None).await);
    let plan = data(server.change(&plan, &y, "add", None).await);
    // A work marker blocks ordinary transitions without minting a claim.
    sqlx::query("UPDATE checklist.tickets SET details=details || '{\"active_verification_request_id\":\"fixture\"}'
        WHERE project_id=$1 AND id=$2").bind(&server.project).bind(id(&y)).execute(&server.fixture.pool).await.unwrap();
    let refused = server
        .response(
            "triage_transition",
            transition_args(&plan, &[&x, &y], "defer"),
            Some(&a),
        )
        .await;
    let no_partial = server.task_now(&x).await["revision"] == x["revision"]
        && server.list(&plan).await["revision"] == plan["revision"];
    sqlx::query(
        "UPDATE checklist.tickets SET details=details-'active_verification_request_id'
        WHERE project_id=$1 AND id=$2",
    )
    .bind(&server.project)
    .bind(id(&y))
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    let ok = data(
        server
            .response(
                "triage_transition",
                transition_args(&plan, &[&x, &y], "defer"),
                Some(&a),
            )
            .await,
    );
    let plan = &ok["triage"];
    let current_x = server.task_now(&x).await;
    let current_y = server.task_now(&y).await;
    let same = data(
        server
            .response(
                "triage_transition",
                transition_args(plan, &[&current_x, &current_y], "defer"),
                Some(&a),
            )
            .await,
    );
    let no_op_unchanged = same["triage"]["revision"] == plan["revision"]
        && server.task_now(&x).await["revision"] == current_x["revision"];
    let subset = code(
        &server
            .response(
                "triage_transition",
                transition_args(plan, &[&current_x], "block"),
                Some(&a),
            )
            .await,
    );
    let mut done_input = transition_args(plan, &[&current_x, &current_y], "complete");
    done_input["expected_direction_cursors"] =
        json!({id(&current_x):"synthetic",id(&current_y):"synthetic"});
    assert_eq!(
        code(
            &server
                .response("triage_transition", done_input, Some(&a))
                .await
        ),
        "CONTEXT_CHANGE_UNAVAILABLE"
    );
    let no_direction = code(
        &server
            .response(
                "triage_transition",
                transition_args(plan, &[&current_x, &current_y], "complete"),
                Some(&a),
            )
            .await,
    );
    let move_args = member_args(&destination, &x, "add");
    let stale_args = transition_args(plan, &[&current_x, &current_y], "cancel");
    let move_admission = server.admission(&a).await;
    let stale_admission = server.admission(&a).await;
    let mut blocker = server.fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut blocker, &server.project)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    let moving = server.agent_command("group_membership", &move_args, &a, &move_admission);
    let transitioning = async {
        second.notified().await;
        server
            .agent_command("triage_transition", &stale_args, &a, &stale_admission)
            .await
    };
    let release = async {
        wait_for_project_waiters(&server, 1).await;
        second.notify_one();
        wait_for_project_waiters(&server, 2).await;
        blocker.commit().await.unwrap();
    };
    let (moved, conflicted, ()) = tokio::join!(moving, transitioning, release);
    data(moved);
    let raced = code(&conflicted);
    let after_race = server.list(plan).await;
    let no_partial_race = after_race["task_ids"] == json!([id(&y)])
        && server.list(&destination).await["task_ids"] == json!([id(&x)])
        && server.task_now(&x).await["revision"] == current_x["revision"]
        && server.task_now(&y).await["revision"] == current_y["revision"];
    let canceled = data(
        server
            .response(
                "triage_transition",
                transition_args(&after_race, &[&current_y], "cancel"),
                Some(&a),
            )
            .await,
    );
    json!({"blocked":code(&refused),"blocker":refused["error"]["details"]["blockers"][0]["code"],
        "no_partial":no_partial,"transition_status":plan["status_category"],"transition_count":plan["member_count"],
        "changed":ok["changed_task_ids"].as_array().unwrap().len(),"same_status_no_op":same["no_op"],
        "same_status_unchanged":no_op_unchanged,"no_direction_cursor":no_direction,"raced":raced,
        "subset_revision":subset,
        "no_partial_race":no_partial_race,"cancel_exit":canceled["triage"]["membership_history"][1]["exit"]["reason"],
        "cancel_archived":canceled["triage"]["archived"],"stable_epics":server.task_now(&x).await["epic_id"]==id(&e)
            && server.task_now(&y).await["epic_id"]==id(&e)})
}

async fn wait_for_project_waiters(server: &Server, count: i64) {
    tokio::time::timeout(Duration::from_secs(8),async {
        loop {
            let waiting:i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()
                 AND wait_event_type='Lock' AND query LIKE '%project_work_fences%FOR UPDATE%'",
            ).fetch_one(&server.fixture.pool).await.unwrap();
            if waiting >= count { break; }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }).await.expect("transaction reached the project fence after optimistic discovery");
}

pub async fn projection_and_membership_batch() {
    let server = Server::start().await;
    let plan = server.plan("Original").await;
    let mut db = server.fixture.pool.acquire().await.unwrap();
    let binding = server.binding(&server.fixture.owner);
    let selector = json!({"triage_id":id(&plan)});
    let read = triages::list(&mut db, &server.project, &selector, &binding)
        .await
        .unwrap();
    let projected = triages::list(
        &mut db,
        &server.project,
        &json!({"triage_id":id(&plan),"fields":["name"]}),
        &binding,
    )
    .await
    .unwrap();
    assert_eq!(
        projected.data["groups"][0],
        json!({
            "id":id(&plan),"name":plan["name"],"key":plan["key"],"revision":plan["revision"]
        })
    );
    assert!(matches!(
        triages::list(
            &mut db,
            crate::identity_fixture::OTHER_PROJECT,
            &selector,
            &binding
        )
        .await,
        Err(ReadError::Rule("NOT_FOUND", _))
    ));
    drop(db);

    let mut intent = json!({"triage_id":id(&plan),"expected_revision":plan["revision"],"name":"Edited","if_match":read.etag});
    let signed = sign_command(
        &server.fixture,
        "triage_edit",
        Some(&server.project),
        &intent,
    )
    .await;
    let receipt = server.signed_triage("triage_edit", &intent, &signed).await;
    let edited = data(receipt.clone());
    assert_eq!(edited["name"], "Edited");
    assert_eq!(
        server.signed_triage("triage_edit", &intent, &signed).await,
        receipt
    );

    intent["name"] = json!("Stale");
    assert_eq!(
        code(&server.response("triage_edit", intent, None).await),
        "REVISION_CONFLICT"
    );

    let epic = server.epic("Stable Epic").await;
    let one = server.task("First member", &epic).await;
    let two = server.task("Second member", &epic).await;
    let mut changes = json!({"triage_id":id(&edited),"expected_revision":edited["revision"],
    "changes":[
        {"task_id":id(&one),"expected_task_revision":one["revision"],"action":"add"},
        {"task_id":id(&two),"expected_task_revision":999,"action":"add"}
    ]});
    let refused = server
        .response("group_membership", changes.clone(), None)
        .await;
    assert_eq!(code(&refused), "REVISION_CONFLICT");
    assert_eq!(server.list(&edited).await["revision"], edited["revision"]);
    assert_eq!(server.list(&edited).await["membership_history"], json!([]));
    changes["changes"][1]["expected_task_revision"] = two["revision"].clone();
    let members = server.owner("group_membership", changes).await;
    assert_eq!(members["task_ids"], json!([id(&one), id(&two)]));
    assert_eq!(server.task_now(&one).await["epic_id"], id(&epic));
    assert_eq!(server.task_now(&two).await["epic_id"], id(&epic));
}

pub async fn wrong_completion_cursor_keys() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let member = server.task("Member", &epic).await;
    let foreign = server.task("Not a member", &epic).await;
    let plan = server.plan("Completion").await;
    let plan = data(server.change(&plan, &member, "add", None).await);
    let mut args = transition_args(&plan, &[&member], "complete");
    args["expected_direction_cursors"] = json!({id(&foreign):"cursor"});
    let signed = sign_command(
        &server.fixture,
        "triage_transition",
        Some(&server.project),
        &args,
    )
    .await;
    let receipt = server
        .signed_triage("triage_transition", &args, &signed)
        .await;
    assert_eq!(code(&receipt), "DIRECTION_CURSOR_REQUIRED");
    assert_eq!(receipt["command_id"], signed.mutation().command_id);
    assert_eq!(
        server
            .signed_triage("triage_transition", &args, &signed)
            .await,
        receipt
    );
    assert_eq!(server.list(&plan).await, plan);
    assert_eq!(
        server.task_now(&member).await["revision"],
        member["revision"]
    );
    assert_eq!(
        server.task_now(&member).await["status_id"],
        member["status_id"]
    );
    assert_eq!(
        server.task_now(&foreign).await["revision"],
        foreign["revision"]
    );
}

pub async fn membership_replacement() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let first = server.task("First", &epic).await;
    let second = server.task("Second", &epic).await;
    let target = server.plan("Target").await;
    let source = server.plan("Source").await;
    let target = data(server.change(&target, &first, "add", None).await);
    let source = data(server.change(&source, &second, "add", None).await);
    let replaced = server.owner("group_membership", json!({
        "triage_id":id(&target),"expected_revision":target["revision"],"changes":[
            {"task_id":id(&first),"expected_task_revision":first["revision"],"action":"remove"},
            {"task_id":id(&second),"expected_task_revision":second["revision"],"action":"add"},
        ],
    })).await;
    assert_eq!(replaced["archived"], false);
    assert_eq!(replaced["task_ids"], json!([id(&second)]));
    assert_eq!(server.list(&source).await["archived"], true);
    let emptied = server.owner("group_membership", json!({
        "triage_id":id(&replaced),"expected_revision":replaced["revision"],"changes":[
            {"task_id":id(&second),"expected_task_revision":second["revision"],"action":"remove"},
        ],
    })).await;
    assert_eq!(emptied["task_ids"], json!([]));
    assert_eq!(emptied["archived"], true);
}

pub async fn issuer_revocation() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "revoked").await;
    let triage = server.start_triage(&agent, "Empty").await;
    revoke_component(&server, &agent.issuer_id).await;
    let fenced = server.list(&triage).await;
    assert_eq!(fenced["orchestration"]["state"], "fenced");
    assert_eq!(fenced["archived"], true);
    assert_eq!(
        fenced["revision"].as_i64().unwrap(),
        triage["revision"].as_i64().unwrap() + 1
    );
    assert_fence_events(&server, &fenced).await;
}

// Exercise the 3I call boundary inside real signed admission. The legacy 5A
// endpoint remains independent until 3I wires the callback into it.
async fn revoke_component(server: &Server, session: &str) {
    let method = "POST /v1/auth/issuers/{id}/revoke";
    let args = json!({"issuer_id":session});
    let signed = sign_command(&server.fixture, method, None, &args).await;
    let receipt = server.fixture.service.submit_owner(
        &server.fixture.owner.access_token, signed.command(method, None, &args), |db, proof| {
            let session = session.to_owned();
            Box::pin(async move {
                let fences = lock_session_work(db, &session, None).await?;
                sqlx::query("UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                    WHERE id=$1 AND revoked_at IS NULL").bind(&session).execute(&mut *db).await?;
                sqlx::query("UPDATE checklist.sessions SET authorization_generation=authorization_generation+1,
                    revision=revision+1,state='fenced' WHERE id=$1").bind(&session).execute(&mut *db).await?;
                let events = reconcile_session_authority(db, &fences, WorkAttribution {
                    principal: proof.principal(), session: None, owner_proof: Some(proof.proof_id()),
                }, SessionAuthorityChange::IssuerRevoked).await?;
                let mut work = TransactionWork::new(json!({"issuer_id":session}));
                work.events = events;
                component_receipt(Ok(work))
            })
        },
    ).await.unwrap();
    assert_eq!(data(terminal_wire(receipt))["issuer_id"], session);
}

async fn assert_fence_events(server: &Server, triage: &Value) {
    let events: Vec<(String, i64, bool)> = sqlx::query_as(
        "SELECT kind,entity_revision::bigint,owner_proof_id IS NOT NULL FROM checklist.events
         WHERE project_id=$1 AND entity_id=$2
           AND kind IN ('triage_orchestration_fenced','triage_archived_automatically')
         ORDER BY kind",
    )
    .bind(&server.project)
    .bind(id(triage))
    .fetch_all(&server.fixture.pool)
    .await
    .unwrap();
    let revision = triage["revision"].as_i64().unwrap();
    assert_eq!(
        events,
        vec![
            ("triage_archived_automatically".into(), revision, true),
            ("triage_orchestration_fenced".into(), revision, true),
        ]
    );
}

pub async fn last_member_exit_and_revocation() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "exit-race").await;
    let triage = server.start_triage(&agent, "Last member").await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let triage = data(server.change(&triage, &ticket, "add", Some(&agent)).await);
    let mut blocker = server.fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut blocker, &server.project)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    let terminal = server.work(&ticket, WorkEvent::Status, None, Some("canceled"));
    let revocation = async {
        second.notified().await;
        revoke_component(&server, &agent.issuer_id).await;
    };
    let release = async {
        wait_for_project_waiters(&server, 1).await;
        second.notify_one();
        wait_for_project_waiters(&server, 2).await;
        blocker.commit().await.unwrap();
    };
    tokio::join!(terminal, revocation, release);
    assert_eq!(
        server.task_now(&ticket).await["status_category"],
        "canceled"
    );
    let fenced = server.list(&triage).await;
    assert_eq!(fenced["task_ids"], json!([]));
    assert_eq!(fenced["archived"], true);
    assert_eq!(fenced["orchestration"]["state"], "fenced");
    assert_eq!(
        fenced["membership_history"][0]["exit"]["reason"],
        "canceled"
    );
    assert_fence_events(&server, &fenced).await;
}

pub async fn reenrollment_authority() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "reenrolled").await;
    let triage = server.start_triage(&agent, "Empty").await;
    let session = &agent.issuer_id;
    let initial_generation: i64 = agent.issuer_generation.parse().unwrap();
    for (prior_generation, preserve_binding) in
        [(initial_generation, true), (initial_generation + 1, false)]
    {
        let mut db = server.fixture.pool.begin().await.unwrap();
        let fences = lock_session_work(&mut db, session, Some(&server.project))
            .await
            .unwrap();
        let new_generation = prior_generation + 1;
        sqlx::query("UPDATE checklist.sessions SET authorization_generation=$2 WHERE id=$1")
            .bind(session)
            .bind(new_generation)
            .execute(&mut *db)
            .await
            .unwrap();
        let events = reconcile_session_authority(
            &mut db,
            &fences,
            WorkAttribution {
                principal: session,
                session: Some((session, new_generation)),
                owner_proof: None,
            },
            SessionAuthorityChange::Reenrolled {
                prior_generation,
                new_generation,
                preserve_binding,
            },
        )
        .await
        .unwrap();
        let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
        if preserve_binding {
            assert_eq!(kinds, ["triage_orchestration_recovery_required"]);
        } else {
            assert_eq!(
                kinds,
                [
                    "triage_orchestration_fenced",
                    "triage_archived_automatically"
                ]
            );
        }
        db.commit().await.unwrap();
        let observed = server.list(&triage).await;
        assert_eq!(observed["archived"], !preserve_binding);
        assert_eq!(
            observed["orchestration"]["id"],
            triage["orchestration"]["id"]
        );
        if preserve_binding {
            assert_eq!(observed["orchestration_connection"], "recovery_required");
        } else {
            assert_eq!(observed["orchestration"]["state"], "fenced");
        }
    }
}

pub async fn plan_restart() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "restarted").await;
    let triage = server.start_triage(&agent, "Restarted").await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let triage = data(server.change(&triage, &ticket, "add", Some(&agent)).await);
    let plan = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&triage, "finish"),
                Some(&agent),
            )
            .await,
    );
    let restarted = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&plan, "start"),
                Some(&agent),
            )
            .await,
    );
    assert_ne!(
        restarted["orchestration"]["id"],
        plan["orchestration"]["id"]
    );
    assert_eq!(
        restarted["orchestration"]["previous_orchestration_id"],
        plan["orchestration"]["id"]
    );
}

pub async fn exit_timestamp() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let plan = server.plan("Plan").await;
    let plan = data(server.change(&plan, &ticket, "add", None).await);
    let departed = data(server.change(&plan, &ticket, "remove", None).await);
    let (stored, timestamp): (Value, Value) = sqlx::query_as(
        "SELECT details->'exit',to_jsonb(exited_at) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id=$2",
    )
    .bind(&server.project)
    .bind(id(&ticket))
    .fetch_one(&server.fixture.pool)
    .await
    .unwrap();
    assert!(stored.get("exited_at").is_none());
    assert_eq!(
        departed["membership_history"][0]["exit"]["exited_at"],
        timestamp
    );
}
