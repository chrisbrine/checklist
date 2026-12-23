use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, sign_command,
};
use checklist_domain::identity::Permission;
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_identity::Credentials;
use checklist_store_media_authoring as media_authoring;
use checklist_store_media_decisions::{self as media_decisions, Fault};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) struct RoundFixture {
    pub(crate) fixture: Arc<Fixture>,
    pub(crate) worker: Credentials,
}

impl RoundFixture {
    pub(crate) async fn new() -> Self {
        let fixture = Arc::new(Fixture::new().await);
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
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].capabilities = capabilities.clone();
        let machine = fixture
            .enroll_approved_machine("fixture-3gc-machine", &key, approval)
            .await;
        let mut binding = native_binding();
        binding.capabilities = capabilities;
        let worker = fixture.agent(&key, &machine, &binding).await;
        Self { fixture, worker }
    }

    pub(crate) async fn seed_type(&self) {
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

    pub(crate) async fn author(&self, method: media_authoring::Method, args: &Value) -> Value {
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

    pub(crate) async fn header(&self, round: &Value, worker: bool) -> Value {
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
}

pub(crate) fn success(receipt: Receipt) -> Result<Value, String> {
    use checklist_store_admission::OperationState;
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => Ok(data),
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        | ReceiptOutcome::Operation(checklist_store_admission::Operation {
            state: OperationState::Failed(Terminal::Failure { code, .. }),
            ..
        }) => Err(code),
        ReceiptOutcome::Operation(checklist_store_admission::Operation {
            state: OperationState::Succeeded(ReceiptBody::Inline(data)),
            ..
        }) => Ok(data),
        outcome => panic!("unexpected result {outcome:?}"),
    }
}

pub(crate) fn fault(fault: Fault) -> String {
    match fault {
        Fault::Rule(code, _) => code.into(),
        Fault::Auth(error) => error.code().into(),
    }
}
