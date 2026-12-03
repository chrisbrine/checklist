use super::{
    identity_fixture::{Fixture, Key, MACHINE_ID, PROJECT, RECOVERY_TEST_KEY, pair, sign_command},
    objects::{Gateway, missing_archive},
    source_capture,
};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, Envelope, KeyPurpose, MachineApproval,
    Origin, Permission, WorkspaceApproval,
};
use checklist_objects::{backend::Maintenance, uploads::Upload};
use checklist_store::{
    Error,
    admission::{
        Access, Admission, Authorize, Caller, Command, CommandDigest, IssuerKind, Operation,
        OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    },
    identity::{Credentials, IdentityService, Mutation},
    projects::ReadError,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{fs, path::Path, sync::Arc};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const ORIGIN: &str = "https://identity.example";
const CAPABILITIES: &[&str] = &[
    "work_claim",
    "task_context",
    "task_get",
    "batch_complete_passing",
    "work_submit",
    "attachment_add",
    "attachment_read",
    "review_context",
    "review_record",
    "review_evidence_add",
    "human_request_create",
    "human_request_revise",
];

pub async fn exercise_mixed_approval(root: &Path) {
    const ANSWER: &str = "human_request_answer";
    let archive = fs::read(root.join("6d-source.archive")).unwrap();
    let capture: Value =
        serde_json::from_slice(&fs::read(root.join("6d-source.json")).unwrap()).unwrap();
    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (key, machine, worker, _) = enroll(&fixture, &capture).await;
    let task = seed(&fixture).await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details,'{policy}',$2) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(json!({"required_gates":["human_approval"]}))
    .execute(&fixture.pool)
    .await
    .unwrap();
    let claim = success(
        workflow(
            &fixture,
            &worker,
            "work_claim",
            json!({"task_id":task,"expected_revision":1}),
        )
        .await,
    );
    let upload = gateway
        .put(&fixture, &worker.issuer_id, &task, &archive, true)
        .await;
    let target = b"Exact attachment for the synthetic human approval";
    let attachment = gateway
        .put_approval_target(&fixture, &worker.issuer_id, &task, target)
        .await;
    let target_digest = Digest::hash(target);
    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let report = attested(
        &fixture,
        &machine,
        &key,
        &admission,
        json!({
            "task_id":task,"attempt_id":claim["id"],"ticket_revision":claim["task"]["revision"],
            "attempt_revision":claim["revision"],"workspace_id":capture["binding"]["workspace_id"],
            "root_fingerprint":capture["binding"]["root_fingerprint"],"object_id":upload.object_id,
            "object_version":upload.object_version,"capture":capture["capture"],
        }),
    );
    let registration = success(
        register(
            &fixture,
            &worker,
            &Origin::parse(ORIGIN).unwrap(),
            &report,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
    );
    let submission = success(workflow(&fixture, &worker, "work_submit", json!({
        "task_id":task,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["task"]["revision"],"acceptance_revision":1,
        "evidence_manifest":{"kind":"source","source_capture":{
            "capture_id":registration["capture_id"],"sha256":registration["sha256"],
        },"artifact_refs":[{"artifact_id":attachment.object_series_id,"sha256":target_digest}]}
    })).await);
    let manifest = submission["manifest_id"].as_str().unwrap();
    let review: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests
         WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='human_approval'",
    )
    .bind(PROJECT)
    .bind(&task)
    .bind(manifest)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let args = json!({"task_id":task,"title":"Inspect exact original","blocking":true,
        "target_attachment_id":attachment.object_series_id,"review_request_id":review,
        "target_manifest_id":manifest,"questions":[{"id":"approve","type":"approval","prompt":"Approve?"}]});
    let write_request = async |method, args: &Value| {
        let admission = fixture
            .service
            .mint(&worker.access_token, Audience::Agent)
            .await
            .unwrap();
        let wire = admission.command_id.to_string();
        fixture
            .service
            .submit_worker_communication(
                &worker.access_token,
                checklist_store::identity::AgentCommand {
                    project: PROJECT,
                    action: checklist_store::identity::AgentAction {
                        method,
                        capability: method,
                        role: "worker",
                        permission: Permission::Write,
                    },
                    args,
                    mutation: mutation(&admission, &wire),
                },
                Some(fixture.store.clone()),
            )
            .await
            .map_err(ReadError::from)
    };
    let request = success(write_request("human_request_create", &args).await);
    let revised = json!({"request_id":request["id"],"expected_revision":request["revision"],
        "patch":{"title":"Inspect the exact attachment and source"}});
    let request = success(write_request("human_request_revise", &revised).await);
    let request_id = request["id"].as_str().unwrap();
    let revision = request["revision"].as_i64().unwrap();
    let args = json!({"request_id":request_id,"expected_revision":revision,"target_sha256":target_digest,
        "answers":[{"question_id":"approve","result":"approved"}]});
    let inspection = fixture
        .service
        .approval_attachment(&fixture.owner.access_token, PROJECT, request_id, revision)
        .await
        .unwrap()
        .unwrap();
    let locator =
        checklist_objects::backend::Locator::new(&inspection.bucket, &inspection.key).unwrap();
    gateway
        .maintenance
        .verify(
            &locator,
            &checklist_objects::backend::ObjectProof {
                bytes: target.len() as u64,
                sha256: target_digest.as_bytes().try_into().unwrap(),
            },
        )
        .await
        .unwrap();

    let (unavailable, listener, _) = missing_archive(&fixture, upload.object_id).await;
    configure_backend(&mut fixture, &unavailable);
    let accept = async |fixture: &Fixture, signed: &super::identity_fixture::Signed| {
        fixture
            .service
            .submit_owner_communication(
                &fixture.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &args),
                fixture.store.clone(),
                Some(inspection.clone()),
            )
            .await
            .map_err(ReadError::from)
    };
    let missing = sign_command(&fixture, ANSWER, Some(PROJECT), &args).await;
    assert_failure(accept(&fixture, &missing).await, "EVIDENCE_STALE");
    let responses: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2",
    )
    .bind(PROJECT)
    .bind(request_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(responses, 0);
    configure_backend(&mut fixture, &gateway.maintenance);
    let valid = sign_command(&fixture, ANSWER, Some(PROJECT), &args).await;
    let passed = success(accept(&fixture, &valid).await);
    assert_eq!(passed["responses"][0]["origin"], "human_ui");
    assert_eq!(
        passed["responses"][0]["target_sha256"],
        json!(target_digest)
    );
    let status: String = sqlx::query_scalar(
        "SELECT status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(status, "done");
    configure_backend(&mut fixture, &unavailable);
    assert_eq!(success(accept(&fixture, &valid).await), passed);
    let responses: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2",
    )
    .bind(PROJECT)
    .bind(request_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(responses, 1);
    listener.abort();
}

pub async fn exercise(root: &Path) {
    let archive =
        fs::read(root.join("6d-source.archive")).expect("real Git capture fixture archive");
    let capture: Value =
        serde_json::from_slice(&fs::read(root.join("6d-source.json")).unwrap()).unwrap();
    let end = archive.len() - 8;
    let catalog_size = u64::from_be_bytes(archive[end..].try_into().unwrap()) as usize;
    let catalog = &archive[end - catalog_size..end];
    assert_eq!(capture["capture"]["sha256"], json!(Digest::hash(catalog)));
    assert_eq!(
        capture["capture"]["archive_sha256"],
        json!(Digest::hash(&archive))
    );
    assert_eq!(&archive[..19], b"checklist-source/1\n");

    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (key, machine, worker, reviewer) = enroll(&fixture, &capture).await;
    let task = seed(&fixture).await;
    let claim = success(
        workflow(
            &fixture,
            &worker,
            "work_claim",
            json!({"task_id":task,"expected_revision":1}),
        )
        .await,
    );
    let bad = gateway
        .put(&fixture, &worker.issuer_id, &task, &archive, false)
        .await;
    let upload = gateway
        .put(&fixture, &worker.issuer_id, &task, &archive, true)
        .await;
    let report = |task: &str, claim: &Value, object: &Upload| {
        json!({
            "task_id":task, "attempt_id":claim["id"], "ticket_revision":claim["task"]["revision"],
            "attempt_revision":claim["revision"], "workspace_id":capture["binding"]["workspace_id"],
            "root_fingerprint":capture["binding"]["root_fingerprint"], "object_id":object.object_id,
            "object_version":object.object_version, "capture":capture["capture"],
        })
    };
    let origin = Origin::parse(ORIGIN).unwrap();
    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let bad_args = attested(
        &fixture,
        &machine,
        &key,
        &admission,
        report(&task, &claim, &bad),
    );
    assert_failure(
        register(
            &fixture,
            &worker,
            &origin,
            &bad_args,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
        "EVIDENCE_STALE",
    );
    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let mut tampered = attested(
        &fixture,
        &machine,
        &key,
        &admission,
        report(&task, &claim, &upload),
    );
    tampered["report"]["capture"]["sha256"] = json!(Digest::hash(b"different catalog"));
    assert_failure(
        register(
            &fixture,
            &worker,
            &origin,
            &tampered,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
        "SOURCE_ATTESTATION_REFUSED",
    );

    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let args = attested(
        &fixture,
        &machine,
        &key,
        &admission,
        report(&task, &claim, &upload),
    );
    let registration = success(
        register(
            &fixture,
            &worker,
            &origin,
            &args,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
    );
    let replay = success(
        register(
            &fixture,
            &worker,
            &origin,
            &args,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
    );
    assert_eq!(registration, replay);
    assert_eq!(registration["sha256"], json!(Digest::hash(catalog)));
    assert_eq!(registration["capture_id"], json!(upload.object_id));

    let attempt = claim["id"].as_str().unwrap();
    let capture_id = registration["capture_id"].as_str().unwrap();
    let held = hold_capture(&fixture, &task, attempt, capture_id).await;
    let verified = [held.verify(&gateway.maintenance).await.unwrap()];
    let record = load_under_fence(&fixture, &task, attempt, capture_id, &verified)
        .await
        .unwrap();
    let source = json!({"capture_id":registration["capture_id"],"sha256":registration["sha256"]});
    source_capture::validate_submission(&source, &record).unwrap();
    let mut wrong = source.clone();
    wrong["sha256"] = json!(Digest::hash(b"wrong exact source target"));
    assert!(matches!(
        source_capture::validate_submission(&wrong, &record),
        Err(ReadError::Rule("EVIDENCE_STALE", _))
    ));
    let submit = |source: &Value| {
        json!({
            "task_id":task, "attempt_id":claim["id"], "claim_token":claim["claim_token"],
            "expected_revision":claim["task"]["revision"], "acceptance_revision":1,
            "evidence_manifest":{"kind":"source","source_capture":source},
        })
    };
    assert_failure(
        workflow(&fixture, &worker, "work_submit", submit(&wrong)).await,
        "EVIDENCE_STALE",
    );
    let (unavailable, backend, missing_requests) =
        missing_archive(&fixture, upload.object_id).await;
    assert_missing_target(&fixture, &task, attempt, capture_id, &unavailable).await;
    configure_backend(&mut fixture, &unavailable);
    assert_failure(
        workflow(&fixture, &worker, "work_submit", submit(&source)).await,
        "EVIDENCE_STALE",
    );
    let manifests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.manifests WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(manifests, 0);
    configure_backend(&mut fixture, &gateway.maintenance);

    let submitted = success(workflow(&fixture, &worker, "work_submit", submit(&source)).await);
    let manifest = submitted["manifest_id"]
        .as_str()
        .expect("immutable manifest");
    let request: (String, String) = sqlx::query_as(
        "SELECT id::text,gate FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3",
    ).bind(PROJECT).bind(&task).bind(manifest).fetch_one(&fixture.pool).await.unwrap();
    let selector = json!({"task_id":task,"review_request_id":request.0,
        "target_manifest_id":manifest,"gate":request.1});
    let mut claim_args = selector.clone();
    claim_args["phase"] = json!("review");
    claim_args["expected_revision"] = submitted["task"]["revision"].clone();
    let reviewed = success(workflow(&fixture, &reviewer, "work_claim", claim_args).await);
    let context = fixture
        .service
        .workflow_read(
            &reviewer.access_token,
            Some(PROJECT),
            "review_context",
            &selector,
        )
        .await
        .unwrap();
    let target = &context["target_manifest"];
    let reviewed_source = &target["evidence"]["source_capture"];
    assert_eq!(reviewed_source, &record);
    assert_eq!(
        target["digest"],
        json!(Digest::canonical(&target["evidence"]).unwrap())
    );
    let contract = &context["review_contract"];
    assert_eq!(
        contract["project_instruction_refs"][0]["link_chain"][1]["target"],
        "manual/rules.md"
    );
    assert_eq!(
        gateway
            .read(&fixture, &reviewer.issuer_id, reviewed_source)
            .await,
        archive
    );

    let mut report_args = selector.clone();
    report_args["attempt_id"] = reviewed["id"].clone();
    report_args["claim_token"] = reviewed["claim_token"].clone();
    report_args["title"] = json!("Synthetic review observations");
    report_args["body"] =
        json!("The exact source archive contains the expected dirty and untracked file bytes.");
    let admission = fixture
        .service
        .mint(&reviewer.access_token, Audience::Agent)
        .await
        .unwrap();
    let reviewer_report = success(
        fixture
            .service
            .write_review_report(
                &reviewer.access_token,
                PROJECT,
                &report_args,
                mutation(&admission, &admission.command_id.to_string()),
                gateway.objects.clone(),
            )
            .await,
    );
    let reviewer_ref =
        json!({"artifact_id":reviewer_report["id"],"sha256":reviewer_report["sha256"]});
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
        "contract_sha256":contract["sha256"],"target_manifest_id":manifest,
        "acceptance":mapped("acceptance"),"project_requirements":mapped("project_requirements"),
        "evidence_refs":[reviewer_ref, source_ref],
        "instruction_coverage":contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed":true,
        "additional_requirements":[{"requirement":"Inspect the captured instructions","source":"AGENTS.md",
            "result":"pass","rationale":"Inspected captured instructions through the link chain.",
            "evidence_refs":[reviewer_ref]}],
    });
    let mut mismatch = verdict.clone();
    mismatch["review_assessment"]["evidence_refs"][1]["sha256"] = wrong["sha256"].clone();
    assert_failure(
        workflow(&fixture, &reviewer, "review_record", mismatch).await,
        "REVIEW_TARGET_MISMATCH",
    );
    assert_missing_target(&fixture, &task, attempt, capture_id, &unavailable).await;
    configure_backend(&mut fixture, &unavailable);
    assert_failure(
        workflow(&fixture, &reviewer, "review_record", verdict.clone()).await,
        "EVIDENCE_STALE",
    );
    let state: String = sqlx::query_scalar(
        "SELECT state::text FROM checklist.review_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(selector["review_request_id"].as_str().unwrap())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(state, "active");
    configure_backend(&mut fixture, &gateway.maintenance);
    assert_eq!(
        missing_requests.load(std::sync::atomic::Ordering::Relaxed),
        4
    );
    backend.abort();
    assert!(backend.await.unwrap_err().is_cancelled());
    let verdict = success(workflow(&fixture, &reviewer, "review_record", verdict).await);
    assert_eq!(verdict["completion"]["completed"], true);

    let mut db = fixture.pool.acquire().await.unwrap();
    held.release(&mut db).await.unwrap();
    drop(db);
    assert!(matches!(
        load_under_fence(&fixture, &task, attempt, capture_id, &verified).await,
        Err(ReadError::Rule("EVIDENCE_STALE", _))
    ));
    let healthy = insert_task(&mut fixture.pool.acquire().await.unwrap()).await;
    let healthy_claim = success(
        workflow(
            &fixture,
            &worker,
            "work_claim",
            json!({"task_id":healthy,"expected_revision":1}),
        )
        .await,
    );
    let healthy_upload = gateway
        .put(&fixture, &worker.issuer_id, &healthy, &archive, true)
        .await;
    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let healthy_args = attested(
        &fixture,
        &machine,
        &key,
        &admission,
        report(&healthy, &healthy_claim, &healthy_upload),
    );
    let healthy_registration = success(
        register(
            &fixture,
            &worker,
            &origin,
            &healthy_args,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await,
    );
    let healthy_attempt = healthy_claim["id"].as_str().unwrap();
    let healthy_capture = healthy_registration["capture_id"].as_str().unwrap();
    let healthy_hold = hold_capture(&fixture, &healthy, healthy_attempt, healthy_capture).await;
    let healthy_verified = [healthy_hold.verify(&gateway.maintenance).await.unwrap()];
    let healthy_source = load_under_fence(
        &fixture,
        &healthy,
        healthy_attempt,
        healthy_capture,
        &healthy_verified,
    )
    .await
    .unwrap();
    batch_completion_with_stale_sibling(
        &fixture,
        &reviewer,
        &healthy,
        healthy_attempt,
        &healthy_source,
    )
    .await;
    healthy_hold
        .release(&mut fixture.pool.acquire().await.unwrap())
        .await
        .unwrap();
    let race_task = insert_task(&mut fixture.pool.acquire().await.unwrap()).await;
    let race_claim = success(
        workflow(
            &fixture,
            &worker,
            "work_claim",
            json!({"task_id":race_task,"expected_revision":1}),
        )
        .await,
    );
    let race_upload = gateway
        .put(&fixture, &worker.issuer_id, &race_task, &archive, true)
        .await;
    let race_report = report(&race_task, &race_claim, &race_upload);
    let race_admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let race_args = attested(&fixture, &machine, &key, &race_admission, race_report);
    let command = race_admission.command_id.to_string();
    let registering = register(
        &fixture,
        &worker,
        &origin,
        &race_args,
        mutation(&race_admission, &command),
    );
    replace_claim_during_registration(&fixture, &reviewer, &race_claim, registering).await;
    let published: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.workflow_records WHERE id=$1)")
            .bind(race_upload.object_id.to_string())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(!published);
    println!(
        "Verified real Git capture, signed registration, exact transfer, submit and independent verdict."
    );
}

async fn load_under_fence(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
    verified: &[source_capture::VerifiedArchive],
) -> Result<Value, ReadError> {
    let mut db = fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    let result =
        source_capture::load_record(&mut db, PROJECT, task, attempt, capture, verified, true).await;
    db.commit().await.unwrap();
    result
}

async fn assert_missing_target(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
    backend: &Maintenance,
) {
    // All database rows still pass availability and exact-version checks.
    let hold = hold_capture(fixture, task, attempt, capture).await;
    assert!(matches!(
        hold.verify(backend).await,
        Err(ReadError::Rule("EVIDENCE_STALE", _))
    ));
    assert!(matches!(
        load_under_fence(fixture, task, attempt, capture, &[]).await,
        Err(ReadError::Rule("EVIDENCE_STALE", _))
    ));
    hold.release(&mut fixture.pool.acquire().await.unwrap())
        .await
        .unwrap();
}

async fn batch_completion_with_stale_sibling(
    fixture: &Fixture,
    caller: &Credentials,
    healthy: &str,
    healthy_attempt: &str,
    source: &Value,
) {
    let mut db = fixture.pool.begin().await.unwrap();
    let stale = insert_task(&mut db).await;
    let stale_attempt = Uuid::new_v4().to_string();
    let stale_capture = Uuid::new_v4().to_string();
    let batch = Uuid::new_v4().to_string();
    let triage = Uuid::new_v4().to_string();
    let batch_digest = Digest::hash(b"synthetic retained review batch");
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,$2,$2,1,'Source hold completion')",
    )
    .bind(PROJECT)
    .bind(&triage)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,triage_revision,digest,details)
         VALUES($1,$2,1,$3,'review',1,1,$4,'{}')",
    ).bind(PROJECT).bind(&batch).bind(&triage).bind(batch_digest.as_bytes())
      .execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
         VALUES($1,$2,1,$3,'implementation','submitted')",
    )
    .bind(PROJECT)
    .bind(&stale_attempt)
    .bind(&stale)
    .execute(&mut *db)
    .await
    .unwrap();
    let mut missing = source.clone();
    missing["capture_id"] = json!(stale_capture);
    missing["archive_attachment_id"] = json!("missing-source-attachment");
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,details)
         VALUES($1,$2,$3,'source_capture',1,$4,'verified',$5)",
    ).bind(&stale_capture).bind(PROJECT).bind(&stale).bind(&stale_attempt).bind(&missing)
      .execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.attempts SET state='submitted' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(healthy_attempt)
        .execute(&mut *db)
        .await
        .unwrap();

    for (ordinal, (task, attempt, source)) in [
        (healthy, healthy_attempt, source),
        (&stale, &stale_attempt, &missing),
    ]
    .into_iter()
    .enumerate()
    {
        let manifest = Uuid::new_v4().to_string();
        let evidence = json!({"kind":"source","source_capture":source,
            "artifact_refs":[],"acceptance_evidence":[]});
        let digest = Digest::canonical(&evidence).unwrap();
        sqlx::query(
            "INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
             VALUES($1,$2,1,$3,$4,$5,1,clock_timestamp(),$6)",
        ).bind(PROJECT).bind(&manifest).bind(task).bind(attempt)
          .bind(digest.as_bytes()).bind(json!({"evidence":evidence,"required_gates":[]}))
          .execute(&mut *db).await.unwrap();
        sqlx::query(
            "UPDATE checklist.tickets SET status_id='review',current_manifest_id=$3,active_attempt_id=NULL,revision=revision+1
             WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(task).bind(&manifest).execute(&mut *db).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,snapshot)
             VALUES($1,$2,$3,$4,$5)",
        )
        .bind(PROJECT)
        .bind(&batch)
        .bind(ordinal as i32)
        .bind(task)
        .bind(json!({"task_id":task,"target_manifest_id":manifest}))
        .execute(&mut *db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,details)
             VALUES($1,$2,1,$3,'review','completed',$4)",
        )
        .bind(PROJECT)
        .bind(Uuid::new_v4().to_string())
        .bind(task)
        .bind(json!({"batch_id":batch,"batch_digest":batch_digest}))
        .execute(&mut *db)
        .await
        .unwrap();
    }
    db.commit().await.unwrap();
    let mut cursors = serde_json::Map::new();
    for task in [healthy, &stale] {
        let context = fixture
            .service
            .workflow_read(
                &caller.access_token,
                Some(PROJECT),
                "task_context",
                &json!({"task_id":task}),
            )
            .await
            .unwrap();
        assert!(context["direction_cursor"].is_string(), "{context}");
        cursors.insert(task.into(), context["direction_cursor"].clone());
    }
    let receipt = success(
        workflow(
            fixture,
            caller,
            "batch_complete_passing",
            json!({"batch_id":batch,"expected_revision":1,"expected_direction_cursors":cursors}),
        )
        .await,
    );
    assert_eq!(receipt["completed_task_ids"], json!([healthy]), "{receipt}");
    let blockers = receipt["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0]["task_id"], stale);
    assert_eq!(blockers[0]["code"], "EVIDENCE_STALE");
}

async fn hold_capture(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
) -> source_capture::ArchiveHold {
    let mut db = fixture.pool.begin().await.unwrap();
    let hold = source_capture::hold_record(&mut db, PROJECT, task, attempt, capture)
        .await
        .unwrap()
        .unwrap();
    db.commit().await.unwrap();
    hold
}

// The shared dispatcher owns bearer/role plumbing. This fixture uses the same
// pre-admission callback and Store's real receipt, issuer and grant locks.
struct RegistrationPolicy;

impl Authorize for RegistrationPolicy {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        checklist_store::projects::lock_project_work(db, PROJECT).await
    }

    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(scope.project(), Some(PROJECT));
        assert_eq!(
            access,
            Access::Command {
                method: source_capture::METHOD
            }
        );
        Ok(())
    }
}

async fn register(
    fixture: &Fixture,
    worker: &Credentials,
    origin: &Origin,
    args: &Value,
    mutation: Mutation<'_>,
) -> Result<Receipt, ReadError> {
    let subject = fixture
        .service
        .authenticate(&worker.access_token, Audience::Agent)
        .await?;
    assert!(
        fixture
            .service
            .agent_has_action(&worker.access_token, source_capture::ACTION)
            .await?
    );
    let registration = source_capture::Registration::new(
        &fixture.service,
        origin,
        &worker.access_token,
        PROJECT,
        args,
        &mutation,
    )
    .await?;
    let (principal, grant_generation, authority_epoch): (String, i64, i64) = sqlx::query_as(
        "SELECT b.principal::text,g.generation::bigint,i.authority_epoch::bigint
         FROM checklist.issuer_bindings b JOIN checklist.project_grants g ON g.issuer_id=b.id
         CROSS JOIN checklist.installation i WHERE b.id=$1 AND g.project_id=$2 AND i.singleton",
    )
    .bind(subject.issuer_id())
    .bind(PROJECT)
    .fetch_one(&fixture.pool)
    .await?;
    let command = Command {
        caller: Caller::Issuer {
            principal: &principal,
            id: subject.issuer_id(),
            kind: IssuerKind::AgentSession,
            generation: subject.generation(),
            authority_epoch,
        },
        scope: Scope::Project {
            id: PROJECT,
            grant_generation,
        },
        method: source_capture::METHOD,
        wire_id: mutation.command_id,
        proof: mutation.admission,
        digest: CommandDigest::from_normalized(source_capture::METHOD, Some(PROJECT), args)?,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    Ok(fixture
        .store
        .submit(&command, &RegistrationPolicy, async |db| {
            registration.apply(db).await
        })
        .await?)
}

async fn replace_claim_during_registration(
    fixture: &Fixture,
    replacement: &Credentials,
    old_claim: &Value,
    registering: impl Future<Output = Result<Receipt, ReadError>>,
) {
    let mut db = fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let waiting = async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))
                 AND query LIKE '%project_work_fences%')",
            )
            .bind(blocker)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::pin!(registering);
    tokio::select! {
        _ = &mut registering => panic!("registration bypassed the project fence"),
        observed = tokio::time::timeout(std::time::Duration::from_secs(5), waiting) => {
            observed.expect("registration waits on the project work fence");
        }
    }
    // The waiting admission must leave both authority rows available to the
    // holder of the project fence.
    sqlx::query("SELECT 1 FROM checklist.issuer_bindings b JOIN checklist.project_grants g ON g.issuer_id=b.id
                 WHERE b.id=$1 AND g.project_id=$2 FOR UPDATE OF b,g NOWAIT")
        .bind(old_claim["session_id"].as_str().unwrap()).bind(PROJECT)
        .fetch_one(&mut *db).await.unwrap();
    let principal: String =
        sqlx::query_scalar("SELECT principal::text FROM checklist.issuer_bindings WHERE id=$1")
            .bind(&replacement.issuer_id)
            .fetch_one(&mut *db)
            .await
            .unwrap();
    let args = json!({"task_id":old_claim["task"]["id"],"expected_revision":old_claim["task"]["revision"],
        "reason":"Synthetic claim replacement"});
    let prepared =
        checklist_store::authority::prepare(&mut db, "work_takeover", PROJECT, &args, None)
            .await
            .unwrap();
    let taken = checklist_store::authority::apply(
        &mut db,
        &prepared,
        "work_takeover",
        &args,
        checklist_store::authority::Subject::Agent {
            session: &replacement.issuer_id,
            principal: &principal,
            generation: replacement.issuer_generation.parse().unwrap(),
        },
        None,
    )
    .await
    .unwrap();
    assert_ne!(taken.outcome["id"], old_claim["id"]);
    db.commit().await.unwrap();
    assert_failure(registering.await, "STALE_CLAIM");
}

async fn enroll(
    fixture: &Fixture,
    capture: &Value,
) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut binding: BrokerBinding = serde_json::from_value(capture["binding"].clone()).unwrap();
    binding.capabilities = CAPABILITIES.iter().map(|name| (*name).into()).collect();
    binding.roles.insert("reviewer".into());
    let approval = MachineApproval {
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.into(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission: Permission::Write,
            capabilities: binding.capabilities.clone(),
        }],
    };
    let target = key.target(MACHINE_ID, KeyPurpose::MachineAttestation);
    let purpose = EnrollmentPurpose::MachineEnroll;
    let approval_args = json!({"purpose":purpose,"target":target,"machine":approval});
    let signed = sign_command(
        fixture,
        "POST /v1/auth/machines/enrollments",
        None,
        &approval_args,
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
    let worker = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = Uuid::new_v4().to_string();
    binding.native_installation = Uuid::new_v4().to_string();
    let reviewer = fixture.agent(&key, &machine, &binding).await;
    (key, machine, worker, reviewer)
}

async fn seed(fixture: &Fixture) -> String {
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'epic','ID-E1',1,'Synthetic')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done'])
        WITH ORDINALITY AS s(name,position)")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    let task = insert_task(&mut db).await;
    db.commit().await.unwrap();
    fixture.store.prepare_event_window().await.unwrap();
    task
}

async fn insert_task(db: &mut PgConnection) -> String {
    let task = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
        VALUES($1,$2,$2,1,'epic','queued','Synthetic Git capture','ready','question',
            '{\"acceptance_revision\":1,\"acceptance\":[]}')")
        .bind(PROJECT).bind(&task).execute(db).await.unwrap();
    task
}

fn attested(
    fixture: &Fixture,
    machine: &Credentials,
    key: &Key,
    admission: &Admission,
    report: Value,
) -> Value {
    let installation = fixture.store.identity();
    let expires_at = (OffsetDateTime::now_utc().replace_nanosecond(0).unwrap()
        + Duration::seconds(30))
    .format(&Rfc3339)
    .unwrap();
    let envelope = Envelope {
        v: 1,
        purpose: "source_capture".into(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: ORIGIN.into(),
        issuer_id: machine.issuer_id.clone(),
        issuer_generation: machine.issuer_generation.clone(),
        challenge_id: admission.command_id.as_uuid(),
        challenge_nonce: admission.proof().strip_prefix("v1.").unwrap().into(),
        expires_at: expires_at.clone(),
        method: source_capture::METHOD.into(),
        project_id: Some(PROJECT.into()),
        command_id: admission.command_id.as_uuid(),
        payload_sha256: Digest::canonical(&report).unwrap(),
    };
    json!({"report":report, "expires_at":expires_at, "signature":key.wire_signature(&envelope)})
}

fn configure_backend(fixture: &mut Fixture, backend: &Maintenance) {
    let (service, operator) = IdentityService::new(
        fixture.store.clone(),
        Origin::parse(ORIGIN).unwrap(),
        RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    fixture.service = Arc::new(service.with_source_maintenance(Some(Arc::new(backend.clone()))));
    fixture.operator = operator;
}

async fn workflow(
    fixture: &Fixture,
    caller: &Credentials,
    method: &'static str,
    args: Value,
) -> Result<Receipt, ReadError> {
    let admission = fixture
        .service
        .mint(&caller.access_token, Audience::Agent)
        .await
        .unwrap();
    fixture
        .service
        .write_workflow(
            &caller.access_token,
            PROJECT,
            method,
            &args,
            mutation(&admission, &admission.command_id.to_string()),
        )
        .await
}

fn mutation<'a>(admission: &'a Admission, command: &'a str) -> Mutation<'a> {
    Mutation {
        command_id: command,
        admission: Some(admission.proof()),
        signature: None,
    }
}

fn success(result: Result<Receipt, ReadError>) -> Value {
    match result {
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))),
            ..
        })
        | Ok(Receipt {
            outcome:
                ReceiptOutcome::Operation(Operation {
                    state: OperationState::Succeeded(ReceiptBody::Inline(body)),
                    ..
                }),
            ..
        }) => body,
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Failure { code, .. }),
            ..
        })
        | Ok(Receipt {
            outcome:
                ReceiptOutcome::Operation(Operation {
                    state: OperationState::Failed(Terminal::Failure { code, .. }),
                    ..
                }),
            ..
        }) => panic!("command failed: {code}"),
        Err(error) => panic!("command refused: {}", read_code(error)),
        _ => panic!("expected terminal inline response"),
    }
}

fn assert_failure(result: Result<Receipt, ReadError>, expected: &str) {
    let code = match result {
        Err(error) => read_code(error).into(),
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Failure { code, .. }),
            ..
        }) => code,
        _ => panic!("expected refused command"),
    };
    assert_eq!(code, expected);
}

fn read_code(error: ReadError) -> &'static str {
    match error {
        ReadError::Rule(code, _) => code,
        ReadError::Auth(error) => error.code(),
    }
}
