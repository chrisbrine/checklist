use super::{
    Credentials, Fixture, Key, ORIGIN, PROJECT, ReadError, RegistrationContext, assert_failure,
    assert_missing_target, claim_task, configure_backend, enroll, hold_capture, insert_task,
    load_under_fence, mutation, replace_claim_during_registration, seed, source_capture,
    stale_details, success, workflow,
};
use crate::objects::{Gateway, missing_archive};
use checklist_domain::identity::{Audience, Digest, Origin};
use checklist_object_operations::{backend::Maintenance, uploads::Upload};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::task::JoinHandle;

#[path = "batch.rs"]
mod batch;

pub(crate) async fn exercise(root: &Path) {
    let archive =
        fs::read(root.join("6d-source.archive")).expect("real Git capture fixture archive");
    let capture: Value =
        serde_json::from_slice(&fs::read(root.join("6d-source.json")).unwrap()).unwrap();
    let catalog = validated_catalog(&archive, &capture);

    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (key, machine, worker, reviewer) = enroll(&fixture, &capture).await;

    let task = seed(&fixture).await;
    let mut case = SourceCase {
        fixture,
        gateway,
        capture,
        archive: &archive,
        key,
        machine,
        worker,
        reviewer,
    };
    let claim = claim_task(&case.fixture, &case.worker, &task).await;
    let bad = case
        .gateway
        .put(
            &case.fixture,
            &case.worker.issuer_id,
            &task,
            &archive,
            false,
        )
        .await;
    let upload = case
        .gateway
        .put(&case.fixture, &case.worker.issuer_id, &task, &archive, true)
        .await;
    let origin = Origin::parse(ORIGIN).unwrap();
    let registration = case
        .register_and_replay(&task, &claim, &bad, &upload, &origin)
        .await;
    assert_eq!(registration["sha256"], json!(Digest::hash(catalog)));
    assert_eq!(registration["capture_id"], json!(upload.object_id));

    Box::pin(case.submit_review_and_release(&task, &claim, &registration, upload.object_id)).await;
    Box::pin(case.complete_healthy_sibling(&origin)).await;
    Box::pin(case.assert_claim_replacement_refuses_registration(&origin)).await;
    println!(
        "Verified real Git capture, signed registration, exact transfer, submit and independent verdict."
    );
}

fn validated_catalog<'a>(archive: &'a [u8], capture: &Value) -> &'a [u8] {
    let end = archive.len() - 8;
    let catalog_size = u64::from_be_bytes(archive[end..].try_into().unwrap()) as usize;
    let catalog = &archive[end - catalog_size..end];
    assert_eq!(capture["capture"]["sha256"], json!(Digest::hash(catalog)));
    assert_eq!(
        capture["capture"]["archive_sha256"],
        json!(Digest::hash(archive))
    );
    assert_eq!(&archive[..19], b"checklist-source/1\n");
    catalog
}

struct SourceCase<'a> {
    fixture: Fixture,
    gateway: Gateway,
    capture: Value,
    archive: &'a [u8],
    key: Key,
    machine: Credentials,
    worker: Credentials,
    reviewer: Credentials,
}

#[derive(Clone, Copy)]
struct CaptureTarget<'a> {
    task: &'a str,
    attempt: &'a str,
    capture_id: &'a str,
}

struct MissingArchive {
    backend: Maintenance,
    listener: JoinHandle<()>,
    requests: Arc<AtomicUsize>,
    wrong: Value,
}

impl SourceCase<'_> {
    fn registration(&self) -> RegistrationContext<'_> {
        RegistrationContext {
            fixture: &self.fixture,
            worker: &self.worker,
            machine: &self.machine,
            key: &self.key,
            capture: &self.capture,
        }
    }

    async fn register_and_replay(
        &self,
        task: &str,
        claim: &Value,
        bad: &Upload,
        upload: &Upload,
        origin: &Origin,
    ) -> Value {
        let context = self.registration();
        let admission = context.admission().await;
        let bad_args = context.attest(&admission, task, claim, bad);
        assert_failure(
            context.register(origin, &admission, &bad_args).await,
            "EVIDENCE_STALE",
        );
        let admission = context.admission().await;
        let mut tampered = context.attest(&admission, task, claim, upload);
        tampered["report"]["capture"]["sha256"] = json!(Digest::hash(b"different catalog"));

        assert_failure(
            context.register(origin, &admission, &tampered).await,
            "SOURCE_ATTESTATION_REFUSED",
        );

        let admission = context.admission().await;
        let args = context.attest(&admission, task, claim, upload);
        let registration = success(context.register(origin, &admission, &args).await);
        let replay = success(context.register(origin, &admission, &args).await);
        assert_eq!(registration, replay);
        registration
    }

    async fn submit_review_and_release(
        &mut self,
        task: &str,
        claim: &Value,
        registration: &Value,
        upload_id: uuid::Uuid,
    ) {
        let attempt = claim["id"].as_str().unwrap();
        let capture_id = registration["capture_id"].as_str().unwrap();
        let target = CaptureTarget {
            task,
            attempt,
            capture_id,
        };
        let held = hold_capture(&self.fixture, task, attempt, capture_id).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let verified = [held.verify(&self.gateway.maintenance, deadline).await];
        let record = load_under_fence(&self.fixture, task, attempt, capture_id, &verified)
            .await
            .unwrap();
        assert_eq!(record["binding_scope"], "codex_cli");
        assert_eq!(record["proof_level"], "isolated");
        let (submitted, missing) = self
            .submit_verified(target, claim, registration, &record, upload_id)
            .await;
        self.review_verified(target, &record, &submitted, missing)
            .await;

        let mut db = self.fixture.pool.acquire().await.unwrap();
        held.release(&mut db).await.unwrap();
        drop(db);
        stale_details(
            Err(
                load_under_fence(&self.fixture, task, attempt, capture_id, &verified)
                    .await
                    .unwrap_err(),
            ),
            "archive_hold_expired",
        );
    }

    async fn submit_verified(
        &mut self,
        target: CaptureTarget<'_>,
        claim: &Value,
        registration: &Value,
        record: &Value,
        object_id: uuid::Uuid,
    ) -> (Value, MissingArchive) {
        let CaptureTarget {
            task,
            attempt,
            capture_id,
        } = target;
        let source =
            json!({"capture_id":registration["capture_id"],"sha256":registration["sha256"]});
        source_capture::validate_submission(&source, record).unwrap();
        let mut wrong = source.clone();
        wrong["sha256"] = json!(Digest::hash(b"wrong exact source target"));
        assert!(matches!(
            source_capture::validate_submission(&wrong, record),
            Err(ReadError::Rule("EVIDENCE_STALE", _))
        ));
        let submit = |source: &Value| {
            json!({
                "task_id":task, "attempt_id":claim["id"], "claim_token":claim["claim_token"],
                "expected_revision":claim["task"]["revision"], "acceptance_revision":1,
                "evidence_manifest":{"kind":"source","source_capture":source},
            })
        };
        let details = stale_details(
            workflow(&self.fixture, &self.worker, "work_submit", submit(&wrong)).await,
            "digest_mismatch",
        );
        assert_eq!(details["expected"]["sha256"], source["sha256"]);
        assert_eq!(details["actual"]["sha256"], wrong["sha256"]);
        let (unavailable, backend, missing_requests) =
            missing_archive(&self.fixture, object_id).await;
        assert_missing_target(&self.fixture, task, attempt, capture_id, &unavailable).await;
        configure_backend(&mut self.fixture, &unavailable);
        let details = stale_details(
            workflow(&self.fixture, &self.worker, "work_submit", submit(&source)).await,
            "archive_unverified",
        );
        assert_eq!(details["actual"]["state"], "object_missing");
        let manifests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.manifests WHERE project_id=$1 AND task_id=$2",
        )
        .bind(PROJECT)
        .bind(task)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(manifests, 0);
        configure_backend(&mut self.fixture, &self.gateway.maintenance);

        let submitted =
            success(workflow(&self.fixture, &self.worker, "work_submit", submit(&source)).await);
        (
            submitted,
            MissingArchive {
                backend: unavailable,
                listener: backend,
                requests: missing_requests,
                wrong,
            },
        )
    }

    async fn review_verified(
        &mut self,
        target: CaptureTarget<'_>,
        record: &Value,
        submitted: &Value,
        missing: MissingArchive,
    ) {
        let (selector, reviewed, context) = self.claim_review(target.task, submitted).await;
        let evidence = &context["target_manifest"];
        let reviewed_source = &evidence["evidence"]["source_capture"];
        assert_eq!(reviewed_source, record);
        assert_eq!(
            evidence["digest"],
            json!(Digest::canonical(&evidence["evidence"]).unwrap())
        );
        let contract = &context["review_contract"];
        assert_eq!(
            contract["project_instruction_refs"][0]["link_chain"][1]["target"],
            "manual/rules.md"
        );
        assert_eq!(
            self.gateway
                .read(&self.fixture, &self.reviewer.issuer_id, reviewed_source)
                .await,
            self.archive
        );

        let reviewer_ref = self.write_review_report(&selector, &reviewed).await;
        let verdict = review_verdict(
            &selector,
            &reviewed,
            contract,
            reviewer_ref,
            reviewed_source,
        );
        self.assert_verdict_rejections_and_complete(target, &selector, verdict, missing)
            .await;
    }

    async fn claim_review(&self, task: &str, submitted: &Value) -> (Value, Value, Value) {
        let manifest = submitted["manifest_id"]
            .as_str()
            .expect("immutable manifest");
        let request: (String, String) = sqlx::query_as(
            "SELECT id::text,gate FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3",
        ).bind(PROJECT).bind(task).bind(manifest).fetch_one(&self.fixture.pool).await.unwrap();
        let selector = json!({"task_id":task,"review_request_id":request.0,
            "target_manifest_id":manifest,"gate":request.1});
        let mut claim_args = selector.clone();
        claim_args["phase"] = json!("review");
        claim_args["expected_revision"] = submitted["task"]["revision"].clone();
        let reviewed =
            success(workflow(&self.fixture, &self.reviewer, "work_claim", claim_args).await);
        let context = self
            .fixture
            .service
            .workflow_read(
                &self.reviewer.access_token,
                Some(PROJECT),
                "review_context",
                &selector,
            )
            .await
            .unwrap();

        (selector, reviewed, context)
    }

    async fn write_review_report(&self, selector: &Value, reviewed: &Value) -> Value {
        let mut report_args = selector.clone();
        report_args["attempt_id"] = reviewed["id"].clone();
        report_args["claim_token"] = reviewed["claim_token"].clone();
        report_args["title"] = json!("Synthetic review observations");
        report_args["body"] =
            json!("The exact source archive contains the expected dirty and untracked file bytes.");
        let admission = self
            .fixture
            .service
            .mint(&self.reviewer.access_token, Audience::Agent)
            .await
            .unwrap();
        let reviewer_report = success(
            self.fixture
                .service
                .write_review_report(
                    &self.reviewer.access_token,
                    PROJECT,
                    &report_args,
                    mutation(&admission, &admission.command_id.to_string()),
                    self.gateway.objects.clone(),
                )
                .await,
        );
        json!({"artifact_id":reviewer_report["id"],"sha256":reviewer_report["sha256"]})
    }

    async fn assert_verdict_rejections_and_complete(
        &mut self,
        target: CaptureTarget<'_>,
        selector: &Value,
        verdict: Value,
        missing: MissingArchive,
    ) {
        let CaptureTarget {
            task,
            attempt,
            capture_id,
        } = target;
        let MissingArchive {
            backend: unavailable,
            listener: backend,
            requests: missing_requests,
            wrong,
        } = missing;
        let mut mismatch = verdict.clone();
        mismatch["review_assessment"]["evidence_refs"][1]["sha256"] = wrong["sha256"].clone();
        assert_failure(
            workflow(&self.fixture, &self.reviewer, "review_record", mismatch).await,
            "REVIEW_TARGET_MISMATCH",
        );
        assert_missing_target(&self.fixture, task, attempt, capture_id, &unavailable).await;
        configure_backend(&mut self.fixture, &unavailable);
        assert_failure(
            workflow(
                &self.fixture,
                &self.reviewer,
                "review_record",
                verdict.clone(),
            )
            .await,
            "EVIDENCE_STALE",
        );
        let state: String = sqlx::query_scalar(
            "SELECT state::text FROM checklist.review_requests WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(selector["review_request_id"].as_str().unwrap())
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(state, "active");
        configure_backend(&mut self.fixture, &self.gateway.maintenance);
        assert_eq!(missing_requests.load(Ordering::Relaxed), 4);
        backend.abort();
        assert!(backend.await.unwrap_err().is_cancelled());
        let verdict =
            success(workflow(&self.fixture, &self.reviewer, "review_record", verdict).await);
        assert_eq!(verdict["completion"]["completed"], true);
    }

    async fn complete_healthy_sibling(&self, origin: &Origin) {
        let healthy = insert_task(&mut self.fixture.pool.acquire().await.unwrap()).await;
        let healthy_claim = claim_task(&self.fixture, &self.worker, &healthy).await;
        let healthy_upload = self
            .gateway
            .put(
                &self.fixture,
                &self.worker.issuer_id,
                &healthy,
                self.archive,
                true,
            )
            .await;
        let context = self.registration();
        let admission = context.admission().await;
        let healthy_args = context.attest(&admission, &healthy, &healthy_claim, &healthy_upload);
        let healthy_registration =
            success(context.register(origin, &admission, &healthy_args).await);
        let healthy_attempt = healthy_claim["id"].as_str().unwrap();
        let healthy_capture = healthy_registration["capture_id"].as_str().unwrap();
        let healthy_hold =
            hold_capture(&self.fixture, &healthy, healthy_attempt, healthy_capture).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let healthy_verified = [healthy_hold
            .verify(&self.gateway.maintenance, deadline)
            .await];
        let healthy_source = load_under_fence(
            &self.fixture,
            &healthy,
            healthy_attempt,
            healthy_capture,
            &healthy_verified,
        )
        .await
        .unwrap();
        batch::batch_completion_with_stale_sibling(
            &self.fixture,
            &self.reviewer,
            &healthy,
            healthy_attempt,
            &healthy_source,
        )
        .await;
        healthy_hold
            .release(&mut self.fixture.pool.acquire().await.unwrap())
            .await
            .unwrap();
    }

    async fn assert_claim_replacement_refuses_registration(&self, origin: &Origin) {
        let race_task = insert_task(&mut self.fixture.pool.acquire().await.unwrap()).await;
        let race_claim = claim_task(&self.fixture, &self.worker, &race_task).await;
        let race_upload = self
            .gateway
            .put(
                &self.fixture,
                &self.worker.issuer_id,
                &race_task,
                self.archive,
                true,
            )
            .await;
        let context = self.registration();
        let race_report = context.report(&race_task, &race_claim, &race_upload);
        let admission = context.admission().await;
        let race_args = context.sign(&admission, race_report);
        let registering = context.register(origin, &admission, &race_args);
        replace_claim_during_registration(&self.fixture, &self.reviewer, &race_claim, registering)
            .await;
        let published: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.workflow_records WHERE id=$1)")
                .bind(race_upload.object_id.to_string())
                .fetch_one(&self.fixture.pool)
                .await
                .unwrap();
        assert!(!published);
    }
}

fn review_verdict(
    selector: &Value,
    reviewed: &Value,
    contract: &Value,
    reviewer_ref: Value,
    reviewed_source: &Value,
) -> Value {
    let source_ref = json!({"source_capture_id":reviewed_source["capture_id"],"sha256":reviewed_source["sha256"]});
    let mapped = |section: &str| {
        contract[section].as_array().unwrap().iter().map(|row| json!({
        "requirement_id":row["id"],"result":"pass","rationale":"Verified fixture archive.",
        "evidence_refs":[reviewer_ref],
    })).collect::<Vec<_>>()
    };

    let mut verdict = selector.clone();
    verdict["attempt_id"] = reviewed["id"].clone();
    verdict["claim_token"] = reviewed["claim_token"].clone();
    verdict["verdict"] = json!("pass");
    verdict["checks"] = json!([]);
    verdict["review_assessment"] = json!({
        "contract_sha256":contract["sha256"],"target_manifest_id":selector["target_manifest_id"],
        "acceptance":mapped("acceptance"),"project_requirements":mapped("project_requirements"),
        "evidence_refs":[reviewer_ref, source_ref],
        "instruction_coverage":contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed":true,
        "additional_requirements":[{"requirement":"Inspect the captured instructions","source":"AGENTS.md",
            "result":"pass","rationale":"Inspected captured instructions through the link chain.",
            "evidence_refs":[reviewer_ref]}],
    });
    verdict
}
