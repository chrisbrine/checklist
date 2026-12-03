use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, RECOVERY_TEST_KEY, machine_approval, native_binding,
    pair, sign_command,
};
use checklist_domain::identity::{
    Audience, EnrollmentPurpose, KeyPurpose, Permission, encode_secret,
};
use checklist_store::{
    Error,
    admission::{
        Access, Authorize, Caller, IssuerKind, OperationRun, Receipt, ReceiptBody, ReceiptOutcome,
        Scope, Terminal,
    },
    identity::{Credentials, Mutation},
    media_authoring,
    media_decisions::{self, Fault, MediaDecisions, Method},
    media_intake::{self, MediaIntake, OperationInput},
    queues::{Lease, WorkerLane},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;
use uuid::Uuid;

pub struct Harness {
    pub fixture: Fixture,
    pub service: MediaDecisions,
    pub intake: MediaIntake,
    pub worker: Credentials,
    http_task: tokio::task::JoinHandle<()>,
    url: String,
    client: reqwest::Client,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.http_task.abort();
    }
}

impl Harness {
    pub async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        for project in [PROJECT, OTHER_PROJECT] {
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(project)
                .execute(&fixture.pool)
                .await
                .unwrap();
        }
        let capabilities = media_decisions::METHODS
            .iter()
            .filter(|m| m.worker())
            .map(|m| m.name().to_owned())
            .chain(["media_round_get".into(), "media_round_publish".into()])
            .collect::<std::collections::BTreeSet<_>>();
        let key = Key::new();
        let target = key.target("fixture-3gc-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].capabilities = capabilities.clone();
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            &fixture,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        let (_, approved) = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .unwrap();
        let machine = pair(
            &fixture.service,
            Audience::Machine,
            &approved.unwrap(),
            &key,
        )
        .await;
        let mut binding = native_binding();
        binding.capabilities = capabilities;
        let worker = fixture.agent(&key, &machine, &binding).await;
        let service = MediaDecisions::new(
            fixture.store.clone(),
            fixture.service.clone(),
            RECOVERY_TEST_KEY,
            1,
        );
        let intake = MediaIntake::new(
            fixture.service.clone(),
            fixture.store.clone(),
            RECOVERY_TEST_KEY,
            1,
            None,
        );
        fn response(_: &axum::http::Extensions, body: &Value) -> axum::response::Response {
            use axum::response::IntoResponse;
            axum::Json(body).into_response()
        }
        let routes = checklist_api::media_decisions::router(service.clone(), response);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let http_task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        Self {
            fixture,
            service,
            intake,
            worker,
            http_task,
            url,
            client,
        }
    }

    pub async fn seed_type(&self) {
        let schema = json!({"schema_version":1,"id":"fixture-text","name":"Text",
            "fields":[],"slots":[{"id":"text","kind":"text","required":true}],"max_candidates":4,
            "layout":{"kind":"text_compare","review_in_draft":true}});
        for (id, family, state, body) in [
            (
                "fixture-text",
                "media_review_type",
                Some("enabled"),
                json!({"enabled":true,"title":"Text",
                "adopted_revision_id":"fixture-text-v1","draft_revision_id":"fixture-text-v1",
                "adoptions":[{"type_revision_id":"fixture-text-v1"}]}),
            ),
            (
                "fixture-text-v1",
                "media_review_type_revision",
                None,
                json!({"type_id":"fixture-text","schema":schema,"rubric":""}),
            ),
        ] {
            sqlx::query("INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,state,details,authored_at)
              VALUES($1,$2,1,$3,$4,$5,$6::jsonb || jsonb_build_object('created_at','2026-12-02T00:00:00Z','record_references',jsonb_build_array()),clock_timestamp())")
                .bind(id).bind(PROJECT).bind(family).bind(body["type_id"].as_str()).bind(state)
                .bind(body).execute(&self.fixture.pool).await.unwrap();
        }
    }

    pub async fn author(&self, method: media_authoring::Method, args: &Value) -> Value {
        let signed = sign_command(&self.fixture, method.name(), Some(PROJECT), args).await;
        let result = self
            .fixture
            .service
            .write_media(
                &self.fixture.owner.access_token,
                method,
                PROJECT,
                args,
                signed.mutation(),
            )
            .await
            .map_err(fault)
            .unwrap();
        success(result).unwrap()
    }

    pub async fn header(&self, round: &Value, worker: bool) -> Value {
        let (credential, method) = if worker {
            (&self.worker, media_authoring::Method::RoundGet)
        } else {
            (&self.fixture.owner, media_authoring::Method::RoundHeader)
        };
        self.fixture
            .service
            .read_media(
                &credential.access_token,
                method,
                PROJECT,
                &json!({"round_id":round}),
            )
            .await
            .map_err(fault)
            .unwrap()
            .data
    }

    pub async fn query(&self, method: Method, args: &Value, worker: bool) -> Result<Value, String> {
        let credential = if worker {
            &self.worker
        } else {
            &self.fixture.owner
        };
        self.service
            .read(&credential.access_token, method, PROJECT, args)
            .await
            .map_err(fault)
    }

    pub async fn decide(&self, method: Method, args: &Value) -> Result<Value, String> {
        let signed = sign_command(&self.fixture, method.name(), Some(PROJECT), args).await;
        let receipt = self
            .service
            .write(
                &self.fixture.owner.access_token,
                method,
                PROJECT,
                args,
                signed.mutation(),
            )
            .await
            .map_err(fault)?;
        let receipt = if method == Method::RoundSuccessor {
            self.settle_successor(receipt, false).await
        } else {
            receipt
        };
        success(receipt)
    }

    pub async fn settle_successor(&self, receipt: Receipt, worker: bool) -> Receipt {
        use checklist_store::admission::OperationState;
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            return receipt;
        };
        if operation.state != OperationState::Queued {
            return receipt;
        }
        let pending = self.start(operation.id, worker).await;
        self.service
            .finish_successor(
                pending.caller(),
                scope(),
                &pending.run,
                &pending.lease,
                &Permit,
            )
            .await
            .unwrap();
        if worker {
            self.fixture
                .service
                .agent_receipt(
                    &self.worker.access_token,
                    PROJECT,
                    checklist_store::identity::AgentAction {
                        method: Method::RoundSuccessor.name(),
                        capability: Method::RoundSuccessor.name(),
                        role: "worker",
                        permission: Permission::Write,
                    },
                    &receipt.command_id,
                )
                .await
                .unwrap()
        } else {
            self.fixture
                .service
                .owner_receipt(
                    &self.fixture.owner.access_token,
                    Some(PROJECT),
                    &receipt.command_id,
                )
                .await
                .unwrap()
        }
    }

    pub async fn signed_http(
        &self,
        method: Method,
        args: &Value,
        signed: &crate::identity_fixture::Signed,
    ) -> Result<Value, String> {
        let mut body = args.clone();
        body["project_id"] = json!(PROJECT);
        let mutation = signed.mutation();
        let headers = mutation.signature.unwrap();
        let response = self
            .client
            .post(format!("{}/v1/commands/{}", self.url, method.name()))
            .bearer_auth(&self.fixture.owner.access_token)
            .header("content-type", "application/json")
            .header("checklist-command-id", mutation.command_id)
            .header("checklist-command-admission", mutation.admission.unwrap())
            .header("checklist-device-id", &headers.device_id)
            .header("checklist-challenge-id", headers.challenge_id.to_string())
            .header(
                "checklist-signature",
                encode_secret(headers.signature.as_bytes()),
            )
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let ok = response.status().is_success();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        if ok {
            Ok(body)
        } else {
            Err(body["error"]["code"].as_str().unwrap().into())
        }
    }

    pub async fn worker_command(&self, method: Method, args: &Value) -> Result<Receipt, String> {
        let admission = self
            .fixture
            .service
            .mint(&self.worker.access_token, Audience::Agent)
            .await
            .unwrap();
        self.worker_write(
            method,
            args,
            &admission.command_id.to_string(),
            Some(admission.proof()),
        )
        .await
    }

    pub async fn worker_write(
        &self,
        method: Method,
        args: &Value,
        command_id: &str,
        admission: Option<&str>,
    ) -> Result<Receipt, String> {
        self.service
            .write(
                &self.worker.access_token,
                method,
                PROJECT,
                args,
                Mutation {
                    command_id,
                    admission,
                    signature: None,
                },
            )
            .await
            .map_err(fault)
    }

    pub async fn preview(&self, round: &Value) -> Value {
        self.intake
            .read(
                &self.fixture.owner.access_token,
                media_intake::Method::PublicationPreview,
                PROJECT,
                &json!({"round_id":round}),
            )
            .await
            .map_err(fault)
            .unwrap()
            .data
    }

    pub async fn publish(&self, args: &Value, worker: bool) -> (Receipt, String) {
        let (immediate, command) = self.commit_publication(args, worker).await;
        let receipt = match immediate {
            Some(receipt) => receipt,
            None => self.publication_receipt(&command, worker).await,
        };
        (receipt, command)
    }

    pub async fn commit_publication(
        &self,
        args: &Value,
        worker: bool,
    ) -> (Option<Receipt>, String) {
        let method = media_intake::Method::Publish;
        let (receipt, command) = if worker {
            let admission = self
                .fixture
                .service
                .mint(&self.worker.access_token, Audience::Agent)
                .await
                .unwrap();
            let id = admission.command_id.to_string();
            let receipt = self
                .intake
                .write(
                    &self.worker.access_token,
                    method,
                    PROJECT,
                    args,
                    Mutation {
                        command_id: &id,
                        admission: Some(admission.proof()),
                        signature: None,
                    },
                )
                .await
                .map_err(fault)
                .unwrap();
            (receipt, id)
        } else {
            let signed = sign_command(&self.fixture, method.name(), Some(PROJECT), args).await;
            let receipt = self.admit_signed_publication(args, &signed).await;
            (receipt, signed.mutation().command_id.to_owned())
        };
        self.finish_publication(receipt, command, worker).await
    }

    pub async fn admit_signed_publication(
        &self,
        args: &Value,
        signed: &crate::identity_fixture::Signed,
    ) -> Receipt {
        self.intake
            .write(
                &self.fixture.owner.access_token,
                media_intake::Method::Publish,
                PROJECT,
                args,
                signed.mutation(),
            )
            .await
            .map_err(fault)
            .unwrap()
    }

    pub async fn finish_publication(
        &self,
        receipt: Receipt,
        command: String,
        worker: bool,
    ) -> (Option<Receipt>, String) {
        let ReceiptOutcome::Operation(op) = receipt.outcome else {
            return (Some(receipt), command);
        };
        let pending = self.start(op.id, worker).await;
        let ReceiptBody::Inline(intent) = &pending.run.intent else {
            panic!("small fixture intent");
        };
        let proof = serde_json::from_value(intent["owner_proof_id"].clone()).unwrap();
        let method = media_intake::Method::Publish;
        self.fixture
            .store
            .finish_operation(
                pending.caller(),
                scope(),
                &pending.run,
                &pending.lease,
                &Permit,
                async |db| {
                    self.intake
                        .apply_operation(
                            db,
                            OperationInput {
                                method,
                                scope: scope(),
                                caller: pending.caller(),
                                args: &intent["args"],
                                command_id: &command,
                                proof,
                                selection: None,
                            },
                        )
                        .await
                },
            )
            .await
            .unwrap();
        (None, command)
    }

    pub async fn publication_receipt(&self, command: &str, worker: bool) -> Receipt {
        let method = media_intake::Method::Publish;
        if worker {
            self.fixture
                .service
                .agent_receipt(
                    &self.worker.access_token,
                    PROJECT,
                    checklist_store::identity::AgentAction {
                        method: method.name(),
                        capability: method.name(),
                        role: "worker",
                        permission: Permission::Write,
                    },
                    command,
                )
                .await
                .unwrap()
        } else {
            self.fixture
                .service
                .owner_receipt(&self.fixture.owner.access_token, Some(PROJECT), command)
                .await
                .unwrap()
        }
    }

    pub async fn start(&self, id: Uuid, worker: bool) -> Pending {
        let lease = self
            .fixture
            .store
            .claim_jobs(
                &WorkerLane {
                    kind: "operation",
                    machine_id: None,
                    owner: Uuid::new_v4(),
                },
                1,
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(lease.target_id, id.to_string());
        let credential = if worker {
            &self.worker
        } else {
            &self.fixture.owner
        };
        let (principal, generation, epoch): (String, i64, i64) = sqlx::query_as(
            "SELECT b.principal::text,b.generation::bigint,i.authority_epoch::bigint
               FROM checklist.issuer_bindings b CROSS JOIN checklist.installation i WHERE b.id=$1",
        )
        .bind(&credential.issuer_id)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        let kind = if worker {
            IssuerKind::AgentSession
        } else {
            IssuerKind::OwnerDevice
        };
        let issuer = credential.issuer_id.clone();
        let caller = Caller::Issuer {
            principal: &principal,
            id: &issuer,
            generation,
            authority_epoch: epoch,
            kind,
        };
        let run = self
            .fixture
            .store
            .start_operation(caller, scope(), id, &lease, &Permit)
            .await
            .unwrap();
        Pending {
            id,
            run,
            lease,
            principal,
            issuer,
            generation,
            epoch,
            kind,
        }
    }
}

pub struct Pending {
    pub id: Uuid,
    pub run: OperationRun,
    pub lease: Lease,
    principal: String,
    issuer: String,
    generation: i64,
    epoch: i64,
    kind: IssuerKind,
}

impl Pending {
    pub fn caller(&self) -> Caller<'_> {
        Caller::Issuer {
            principal: &self.principal,
            id: &self.issuer,
            generation: self.generation,
            authority_epoch: self.epoch,
            kind: self.kind,
        }
    }
}

pub fn scope() -> Scope<'static> {
    Scope::Project {
        id: PROJECT,
        grant_generation: 1,
    }
}

pub struct Permit;
impl Authorize for Permit {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        Ok(())
    }
}

pub fn success(receipt: Receipt) -> Result<Value, String> {
    use checklist_store::admission::OperationState;
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => Ok(data),
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        | ReceiptOutcome::Operation(checklist_store::admission::Operation {
            state: OperationState::Failed(Terminal::Failure { code, .. }),
            ..
        }) => Err(code),
        ReceiptOutcome::Operation(checklist_store::admission::Operation {
            state: OperationState::Succeeded(ReceiptBody::Inline(data)),
            ..
        }) => Ok(data),
        outcome => panic!("unexpected result {outcome:?}"),
    }
}

pub fn fault(fault: Fault) -> String {
    match fault {
        Fault::Rule(code, _) => code.into(),
        Fault::Auth(error) => error.code().into(),
    }
}
