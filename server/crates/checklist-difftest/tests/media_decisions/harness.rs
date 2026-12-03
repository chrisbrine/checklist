use crate::identity_fixture::{PROJECT, RECOVERY_TEST_KEY, sign_command};
use crate::round_fixture::RoundFixture;
pub(crate) use crate::round_fixture::{fault, success};
use checklist_domain::identity::{Audience, Permission, encode_secret};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, OperationRun, Receipt, ReceiptBody, ReceiptOutcome,
    Scope,
};
use checklist_store_core::Error;
use checklist_store_media_decisions::Method;
use checklist_store_media_intake as media_intake;
use checklist_store_media_service::media_decisions::{
    DeletionProgress, DeletionRun, PreparedDeletion,
};
use checklist_store_runtime::identity::Mutation;
use checklist_store_runtime::media_decisions::MediaDecisions;
use checklist_store_runtime::media_intake::{MediaIntake, OperationInput};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;
use uuid::Uuid;

pub(crate) struct Harness {
    round: RoundFixture,
    pub service: MediaDecisions,
    pub intake: MediaIntake,
    http_task: tokio::task::JoinHandle<()>,
    url: String,
    client: reqwest::Client,
}

impl std::ops::Deref for Harness {
    type Target = RoundFixture;

    fn deref(&self) -> &Self::Target {
        &self.round
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.http_task.abort();
    }
}

impl Harness {
    pub(crate) async fn new() -> Self {
        let round = RoundFixture::new().await;
        let fixture = &round.fixture;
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
            round,
            service,
            intake,
            http_task,
            url,
            client,
        }
    }

    pub(super) async fn assert_one_manifest(&self, round: &Value) {
        let manifests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND round_id=$2
             AND family='media_round_manifest'",
        )
        .bind(PROJECT)
        .bind(round.as_str())
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(manifests, 1);
    }

    pub(super) async fn read_item(&self, round: &Value, item: &Value) -> Value {
        self.fixture
            .service
            .read_media(
                &self.fixture.owner.access_token,
                checklist_store_media_authoring::Method::ItemGet,
                PROJECT,
                &json!({"round_id":round,"item_id":item}),
            )
            .await
            .map_err(fault)
            .unwrap()
            .data
    }

    pub(crate) async fn query(
        &self,
        method: Method,
        args: &Value,
        worker: bool,
    ) -> Result<Value, String> {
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

    pub(crate) async fn decide(&self, method: Method, args: &Value) -> Result<Value, String> {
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

    pub(crate) async fn settle_successor(&self, receipt: Receipt, worker: bool) -> Receipt {
        use checklist_store_admission::OperationState;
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
                    checklist_store_identity_service::assembly::AgentAction {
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

    pub(crate) async fn signed_http(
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

    pub(crate) async fn worker_command(
        &self,
        method: Method,
        args: &Value,
    ) -> Result<Receipt, String> {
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

    pub(crate) async fn worker_write(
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

    pub(crate) async fn preview(&self, round: &Value) -> Value {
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

    pub(crate) async fn publish(&self, args: &Value, worker: bool) -> (Receipt, String) {
        let (immediate, command) = self.commit_publication(args, worker).await;
        let receipt = match immediate {
            Some(receipt) => receipt,
            None => self.publication_receipt(&command, worker).await,
        };
        (receipt, command)
    }

    pub(crate) async fn commit_publication(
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

    pub(crate) async fn admit_signed_publication(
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

    pub(crate) async fn finish_publication(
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
                (pending.caller(), scope()),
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

    pub(crate) async fn publication_receipt(&self, command: &str, worker: bool) -> Receipt {
        let method = media_intake::Method::Publish;
        if worker {
            self.fixture
                .service
                .agent_receipt(
                    &self.worker.access_token,
                    PROJECT,
                    checklist_store_identity_service::assembly::AgentAction {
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

    pub(super) async fn sign_delete(&self, args: &Value) -> crate::identity_fixture::Signed {
        sign_command(
            &self.fixture,
            Method::RoundDelete.name(),
            Some(PROJECT),
            args,
        )
        .await
    }

    pub(super) async fn start_owner_deletion(
        &self,
        args: &Value,
    ) -> (crate::identity_fixture::Signed, Value, Pending) {
        let signed = self.sign_delete(args).await;
        let accepted = self.deletion_receipt(args, &signed).await.unwrap();
        let pending = self.start_accepted(&accepted).await;
        (signed, accepted, pending)
    }

    pub(super) async fn deletion_receipt(
        &self,
        args: &Value,
        signed: &crate::identity_fixture::Signed,
    ) -> Result<Value, String> {
        self.signed_http(Method::RoundDelete, args, signed).await
    }

    pub(super) async fn canceled_round(&self, title: &str, reason: &str) -> Value {
        use checklist_store_media_authoring::Method as A;
        let round = self
            .author(
                A::RoundCreate,
                &json!({"type_id":"fixture-text","title":title}),
            )
            .await;
        self.author(
            A::RoundCancel,
            &json!({"round_id":round["id"],"reason":reason,
            "expected_revision":round["revision"]}),
        )
        .await
    }

    pub(super) async fn start_accepted(&self, accepted: &Value) -> Pending {
        self.start(
            serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
            false,
        )
        .await
    }

    pub(crate) async fn start(&self, id: Uuid, worker: bool) -> Pending {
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

pub(crate) struct Pending {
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
    pub(super) async fn prepare_deletion(&self, h: &Harness) -> PreparedDeletion {
        h.service
            .prepare_deletion(self.caller(), scope(), &self.run)
            .await
            .unwrap()
    }

    pub(super) async fn advance_deletion(
        &self,
        h: &Harness,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        h.service
            .advance_deletion(
                DeletionRun {
                    caller: self.caller(),
                    scope: scope(),
                    run: &self.run,
                    lease: &self.lease,
                    policy: &Permit,
                },
                prepared,
            )
            .await
    }

    pub(super) async fn finish_deletion(
        &self,
        h: &Harness,
        mut prepared: PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        loop {
            let progress = self.advance_deletion(h, &mut prepared).await?;
            if !matches!(progress, DeletionProgress::Committed) {
                return Ok(progress);
            }
        }
    }

    pub(super) async fn operation(&self, h: &Harness) -> checklist_store_admission::Operation {
        h.fixture
            .store
            .operation_get(self.caller(), scope(), self.id, &Permit)
            .await
            .unwrap()
    }

    pub(crate) fn caller(&self) -> Caller<'_> {
        Caller::Issuer {
            principal: &self.principal,
            id: &self.issuer,
            generation: self.generation,
            authority_epoch: self.epoch,
            kind: self.kind,
        }
    }
}

pub(crate) fn scope() -> Scope<'static> {
    Scope::Project {
        id: PROJECT,
        grant_generation: 1,
    }
}

pub(crate) struct Permit;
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
