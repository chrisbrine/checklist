use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT, RECOVERY_TEST_KEY, machine_approval,
    native_binding, sign_command,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Audience, Permission, encode_secret};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, Operation, OperationRun, OperationState, Receipt,
    ReceiptBody, ReceiptOutcome, Scope, Terminal,
};
use checklist_store_core::Error;
use checklist_store_identity::Credentials;
use checklist_store_identity::owner::OwnerHeaders;
use checklist_store_media_intake::{METHODS, Method};
use checklist_store_runtime::media_intake::{
    MediaIntake, MediaObjects, OperationInput, PreparedSelection,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(crate) struct Harness {
    pub fixture: Fixture,
    pub intake: MediaIntake,
    worker: Credentials,
    peer: Credentials,
    pub(crate) base: String,
    pub(crate) client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Harness {
    pub(crate) async fn new(
        object_service: impl FnOnce(&Fixture) -> Option<Arc<MediaObjects>>,
    ) -> Self {
        let fixture = Fixture::new().await;
        let objects = object_service(&fixture);
        fixture.store.prepare_event_window().await.unwrap();
        for project in [PROJECT, OTHER_PROJECT] {
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(project)
                .execute(&fixture.pool)
                .await
                .unwrap();
        }

        let caps: std::collections::BTreeSet<_> = METHODS
            .iter()
            .filter(|m| m.worker())
            .map(|m| m.name().to_owned())
            .chain(["media_round_get".into()])
            .collect();
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].capabilities = caps.clone();
        let machine = fixture
            .enroll_approved_machine("fixture-3gb-machine", &key, approval)
            .await;
        let mut binding = native_binding();
        binding.capabilities = caps;
        let worker = fixture.agent(&key, &machine, &binding).await;
        binding.conversation = "conversation-3gb-peer".into();
        let peer = fixture.agent(&key, &machine, &binding).await;

        let intake = MediaIntake::new(
            fixture.service.clone(),
            fixture.store.clone(),
            RECOVERY_TEST_KEY,
            1,
            objects,
        );
        let (base, client, server) = serve_intake(&fixture, &intake).await;
        Self {
            fixture,
            intake,
            worker,
            peer,
            base,
            client,
            server,
        }
    }

    fn credentials(&self, user: User) -> (&Credentials, Audience) {
        match user {
            User::Owner => (&self.fixture.owner, Audience::Owner),
            User::Worker => (&self.worker, Audience::Agent),
            User::Peer => (&self.peer, Audience::Agent),
        }
    }

    pub(crate) async fn create_round(&self, title: &str) -> Value {
        use checklist_store_media_authoring::Method as A;
        let mut db = self.fixture.pool.begin().await.unwrap();
        // Bootstrap just the authored definition for this package. The normal authoring
        // gate separately checks create/adopt. Subsequent round creation uses signed 3Ga.
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.media_records WHERE project_id=$1 AND id='plain-text')",
        ).bind(PROJECT).fetch_one(&mut *db).await.unwrap();
        if !exists {
            let schema = json!({"schema_version":1,"id":"plain-text","name":"Text",
                "fields":[{"id":"votes","kind":"number"}],
                "slots":[{"id":"text","kind":"text","required":true},{"id":"sound","kind":"audio"}],"max_candidates":4});
            for (id, family, body) in [
                (
                    "plain-text",
                    "media_review_type",
                    json!({
                        "id":"plain-text","project_id":PROJECT,"revision":1,"state":"enabled","title":"Text",
                        "draft_revision_id":"plain-text-v1","adopted_revision_id":"plain-text-v1",
                        "adoptions":[{"type_revision_id":"plain-text-v1"}],"enabled":true,
                        "created_at":"2026-12-02T00:00:00Z","record_references":[]
                    }),
                ),
                (
                    "plain-text-v1",
                    "media_review_type_revision",
                    json!({
                        "id":"plain-text-v1","project_id":PROJECT,"revision":1,"type_id":"plain-text",
                        "schema":schema,"rubric":"","created_at":"2026-12-02T00:00:00Z","record_references":[]
                    }),
                ),
            ] {
                sqlx::query("INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,state,details,authored_at)
                    VALUES($1,$2,1,$3,$4,$5,$6,clock_timestamp())")
                    .bind(id).bind(PROJECT).bind(family).bind(body["type_id"].as_str())
                    .bind(body["state"].as_str()).bind(&body).execute(&mut *db).await.unwrap();
            }
        }
        db.commit().await.unwrap();
        let args = json!({"type_id":"plain-text","title":title});
        let signed = sign_command(&self.fixture, A::RoundCreate.name(), Some(PROJECT), &args).await;
        let receipt = self
            .fixture
            .service
            .write_media(
                &self.fixture.owner.access_token,
                A::RoundCreate,
                PROJECT,
                &args,
                signed.mutation(),
            )
            .await
            .unwrap_or_else(|fault| panic!("{fault:?}"));
        success(receipt)
    }

    pub(crate) async fn get(
        &self,
        user: User,
        project: &str,
        args: &Value,
    ) -> Result<Value, String> {
        data(self.get_response(user, project, args, None).await).await
    }

    pub(crate) async fn get_response(
        &self,
        user: User,
        project: &str,
        args: &Value,
        if_none_match: Option<&str>,
    ) -> reqwest::Response {
        let (credential, _) = self.credentials(user);
        let mut url =
            reqwest::Url::parse(&format!("{}/v1/queries/media_intake_get", self.base)).unwrap();
        let mut query = url.query_pairs_mut();
        query.append_pair("project_id", project);
        for (field, value) in args.as_object().unwrap() {
            query.append_pair(
                field,
                &value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
        drop(query);
        let mut request = self.client.get(url).bearer_auth(&credential.access_token);
        if let Some(tag) = if_none_match {
            request = request.header("if-none-match", tag);
        }
        request.send().await.unwrap()
    }

    pub(crate) async fn preview(&self, user: User, round: &str) -> Result<Value, String> {
        self.preview_args(user, &json!({"round_id":round})).await
    }

    pub(crate) async fn preview_args(&self, user: User, args: &Value) -> Result<Value, String> {
        let (credential, _) = self.credentials(user);
        let url = format!("{}/v1/commands/media_publication_preview", self.base);
        let mut body = args.clone();
        body["project_id"] = json!(PROJECT);
        let response = self
            .client
            .post(url)
            .bearer_auth(&credential.access_token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        data(response).await
    }

    pub(crate) async fn worker_round(&self, user: User, round: &str) -> Value {
        self.read_authoring(
            user,
            checklist_store_media_authoring::Method::RoundGet,
            &json!({"round_id":round}),
        )
        .await
    }

    pub(crate) async fn read_authoring(
        &self,
        user: User,
        method: checklist_store_media_authoring::Method,
        args: &Value,
    ) -> Value {
        let (credential, _) = self.credentials(user);
        self.fixture
            .service
            .read_media(&credential.access_token, method, PROJECT, args)
            .await
            .unwrap_or_else(|fault| panic!("{method:?}: {fault:?}"))
            .data
    }

    pub(crate) async fn command(
        &self,
        user: User,
        method: Method,
        args: &Value,
    ) -> Result<Value, String> {
        let signed = self.sign(user, method, args).await;
        let result = self.send(user, method, args, &signed).await?;
        if result["command_outcome"] == "accepted" {
            let pending = self.start(user, method, &result).await;
            self.finish(method, pending)
                .await
                .map_err(|e| e.code().to_owned())?;
            let terminal = self.send(user, method, args, &signed).await?;
            Ok(terminal["data"].clone())
        } else {
            Ok(result["data"].clone())
        }
    }

    pub(crate) async fn sign(&self, user: User, method: Method, args: &Value) -> Signed {
        if user == User::Owner {
            return Signed::Owner(
                sign_command(&self.fixture, method.name(), Some(PROJECT), args).await,
            );
        }
        let (credential, audience) = self.credentials(user);
        let proof = self
            .fixture
            .service
            .mint(&credential.access_token, audience)
            .await
            .unwrap();
        Signed::Agent(proof)
    }

    pub(crate) async fn send(
        &self,
        user: User,
        method: Method,
        args: &Value,
        proof: &Signed,
    ) -> Result<Value, String> {
        self.send_with_owner_headers(user, method, args, proof, None)
            .await
    }

    pub(crate) async fn send_with_owner_headers(
        &self,
        user: User,
        method: Method,
        args: &Value,
        proof: &Signed,
        fresh: Option<&OwnerHeaders>,
    ) -> Result<Value, String> {
        let (credentials, _) = self.credentials(user);
        let address = format!("{}/v1/commands/{}", self.base, method.name());
        let mut body = args.clone();
        let if_match = body.as_object_mut().unwrap().remove("if_match");
        body["project_id"] = json!(PROJECT);
        let (id, admission) = match proof {
            Signed::Owner(proof) => {
                let mutation = proof.mutation();
                (mutation.command_id.to_owned(), mutation.admission.unwrap())
            }
            Signed::Agent(proof) => (proof.command_id.to_string(), proof.proof()),
        };
        let mut request = self
            .client
            .post(address)
            .bearer_auth(&credentials.access_token)
            .header("checklist-command-id", id)
            .header("checklist-command-admission", admission)
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(tag) = if_match {
            request = request.header("if-match", tag.as_str().unwrap());
        }
        if let Signed::Owner(proof) = proof {
            let headers = fresh.unwrap_or(&proof.headers);
            request = request
                .header("checklist-device-id", &headers.device_id)
                .header("checklist-challenge-id", headers.challenge_id.to_string())
                .header(
                    "checklist-signature",
                    encode_secret(headers.signature.as_bytes()),
                );
        }
        let response = request.send().await.unwrap();
        let ok = response.status().is_success();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        if ok {
            Ok(body)
        } else {
            Err(body["error"]["code"]
                .as_str()
                .expect("error code")
                .to_owned())
        }
    }

    pub(crate) async fn start(&self, user: User, method: Method, accepted: &Value) -> Pending {
        let id: Uuid = serde_json::from_value(accepted["operation_id"].clone()).unwrap();
        let args = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        let lease = self
            .fixture
            .store
            .claim_jobs(&args, 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(lease.target_id, id.to_string());
        let identity = self.worker_identity(user).await;
        let policy = Runner {
            issuer: identity.issuer.clone(),
        };
        let run = self
            .fixture
            .store
            .start_operation(identity.caller(), identity.scope(), id, &lease, &policy)
            .await
            .unwrap();
        let command_id = accepted["command_id"].as_str().unwrap().to_owned();
        let intent = self.operation_intent(&run.intent).await;
        let proof = self
            .check_owner_proof(method, &intent, &command_id, &identity.issuer)
            .await;
        let work = OperationInput {
            method,
            scope: identity.scope(),
            caller: identity.caller(),
            args: &intent["args"],
            command_id: &command_id,
            proof,
            selection: None,
        };
        let selection = self.intake.prepare_selected(&work).await.unwrap();
        Pending {
            identity,
            lease,
            run,
            command_id,
            intent,
            proof,
            selection,
        }
    }

    async fn operation_intent(&self, body: &ReceiptBody) -> Value {
        match body {
            ReceiptBody::Inline(data) => data.clone(),
            ReceiptBody::Payload(id) => {
                let parts: Vec<Vec<u8>> = sqlx::query_scalar(
                    "SELECT data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
                )
                .bind(id)
                .fetch_all(&self.fixture.pool)
                .await
                .unwrap();
                serde_json::from_slice(&parts.concat()).unwrap()
            }
        }
    }

    async fn check_owner_proof(
        &self,
        method: Method,
        intent: &Value,
        command_id: &str,
        issuer: &str,
    ) -> Option<Uuid> {
        let proof =
            serde_json::from_value::<Option<Uuid>>(intent["owner_proof_id"].clone()).unwrap();
        if let Some(proof) = proof {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.owner_proofs WHERE challenge_id=$1
                AND device_id=$2 AND command_id=$3 AND project_id=$4 AND action=$5)",
            )
            .bind(proof)
            .bind(issuer)
            .bind(command_id.parse::<Uuid>().unwrap())
            .bind(PROJECT)
            .bind(method.name())
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap();
            assert!(exists);
        }
        proof
    }

    pub(crate) async fn finish(&self, method: Method, pending: Pending) -> Result<(), Error> {
        let identity = &pending.identity;
        let policy = Runner {
            issuer: identity.issuer.clone(),
        };
        let service = &self.intake;
        self.fixture
            .store
            .finish_operation(
                (identity.caller(), identity.scope()),
                &pending.run,
                &pending.lease,
                &policy,
                async |db| {
                    service
                        .apply_operation(
                            db,
                            OperationInput {
                                method,
                                scope: identity.scope(),
                                caller: identity.caller(),
                                args: &pending.intent["args"],
                                command_id: &pending.command_id,
                                proof: pending.proof,
                                selection: pending.selection.as_ref(),
                            },
                        )
                        .await
                },
            )
            .await
    }

    async fn worker_identity(&self, user: User) -> Stamp {
        let (credentials, audience) = self.credentials(user);
        let issuer = self
            .fixture
            .service
            .authenticate(&credentials.access_token, audience)
            .await
            .unwrap()
            .issuer_id()
            .to_owned();
        let (principal, generation, grant, epoch) = sqlx::query_as(
            "SELECT b.principal::text,b.generation::bigint,g.generation::bigint,i.authority_epoch::bigint
             FROM checklist.issuer_bindings b JOIN checklist.project_grants g ON g.issuer_id=b.id
             CROSS JOIN checklist.installation i WHERE b.id=$1 AND g.project_id=$2",
        ).bind(&issuer).bind(PROJECT).fetch_one(&self.fixture.pool).await.unwrap();
        Stamp {
            issuer,
            principal,
            generation,
            grant,
            epoch,
            owner: user == User::Owner,
        }
    }
}

async fn serve_intake(
    fixture: &Fixture,
    intake: &MediaIntake,
) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
    fn reply(_: &Extensions, value: &Value) -> Response {
        Json(value).into_response()
    }
    let routes = checklist_api::media_intake::router(intake.clone(), reply)
        .merge(checklist_api::media_intake::document_router(
            intake.clone(),
            reply,
        ))
        .merge(checklist_api::media_authoring::router(
            fixture.service.clone(),
            reply,
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    (base, client, server)
}

async fn data(response: reqwest::Response) -> Result<Value, String> {
    let success = response.status().is_success();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    if success {
        Ok(body["data"].clone())
    } else {
        Err(body["error"]["code"].as_str().expect("code").to_owned())
    }
}

pub(crate) enum Signed {
    Owner(crate::identity_fixture::Signed),
    Agent(checklist_store_admission::Admission),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum User {
    Owner,
    Worker,
    Peer,
}

pub(crate) struct Pending {
    identity: Stamp,
    lease: Lease,
    run: OperationRun,
    command_id: String,
    intent: Value,
    proof: Option<Uuid>,
    selection: Option<PreparedSelection>,
}

struct Stamp {
    issuer: String,
    principal: String,
    generation: i64,
    grant: i64,
    epoch: i64,
    owner: bool,
}
impl Stamp {
    fn caller(&self) -> Caller<'_> {
        Caller::Issuer {
            principal: &self.principal,
            id: &self.issuer,
            generation: self.generation,
            authority_epoch: self.epoch,
            kind: if self.owner {
                IssuerKind::OwnerDevice
            } else {
                IssuerKind::AgentSession
            },
        }
    }
    fn scope(&self) -> Scope<'_> {
        Scope::Project {
            id: PROJECT,
            grant_generation: self.grant,
        }
    }
}

struct Runner {
    issuer: String,
}
impl Authorize for Runner {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Access::RunOperation { method } = access else {
            return Err(Error::Unauthorized);
        };
        if scope.project() != Some(PROJECT) || Method::operation(method).is_none() {
            return Err(Error::Unauthorized);
        }
        if caller.principal() == OWNER_PRINCIPAL {
            return Ok(());
        }
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,'worker',$3,true))",
        )
        .bind(&self.issuer)
        .bind(PROJECT)
        .bind(method)
        .fetch_one(db)
        .await?;
        if !allowed {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

fn success(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data)))
        | ReceiptOutcome::Operation(Operation {
            state: OperationState::Succeeded(ReceiptBody::Inline(data)),
            ..
        }) => data,
        outcome => panic!("unexpected outcome {outcome:?}"),
    }
}
