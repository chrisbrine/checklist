use super::*;
use checklist_store_authority::prepare;

#[path = "finding_refs.rs"]
pub(crate) mod finding_refs;

pub(crate) async fn exact_direction_cursor() {
    let case = Case::new().await;
    let task = case.task("Direction cursor").await;
    let claim = case.claim(&task, 0).await;
    set_project_brief(&case, "First approved project brief").await;
    let mut args = auth(&claim);
    args["acceptance_revision"] = 1.into();
    args["evidence_manifest"] =
        json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}});
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "DIRECTION_CURSOR_REQUIRED"
    );
    check_cursor_binding(&case, &task, args).await;
}

async fn set_project_brief(case: &Case, brief: &str) {
    sqlx::query("UPDATE checklist.projects SET details=details || jsonb_build_object('brief',$2::text) WHERE id=$1")
        .bind(PROJECT).bind(brief).execute(&case.fixture.pool).await.unwrap();
}

async fn mint_cursor(case: &Case, task: &Value, p: usize) -> String {
    let mut db = case.fixture.pool.begin().await.unwrap();
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *db)
        .await
        .unwrap();
    let cursor = review::mint_direction_cursor(
        &case.fixture.store,
        &mut db,
        PROJECT,
        id(task),
        &case.subject(p),
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
    cursor
}

async fn check_cursor_binding(case: &Case, task: &Value, mut args: Value) {
    args["direction_cursor"] = json!(mint_cursor(case, task, 1).await);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "CURSOR_RESET"
    );
    args["direction_cursor"] = json!(mint_cursor(case, task, 0).await);
    set_project_brief(case, "Revised project brief").await;
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "CURSOR_RESET"
    );
    assert_eq!(case.status(task).await, "active");
    args["direction_cursor"] = json!(mint_cursor(case, task, 0).await);
    assert!(case.command(0, "work_submit", args).await.is_ok());
}

pub(crate) async fn exact_acceptance_map() {
    let case = Case::new().await;
    let task = case.task("Acceptance evidence").await;
    sqlx::query(
        "UPDATE checklist.tickets SET details=jsonb_set(details,'{acceptance}',$3::jsonb)
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&task))
    .bind(json!([
        "Carry the approved check.",
        "Observe the only applicable decision."
    ]))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let claim = case.claim(&task, 0).await;
    let mut args = auth(&claim);
    args["acceptance_revision"] = 1.into();
    args["evidence_manifest"] = json!({"kind":"decision","decision":{"text":"Synthetic exact decision"},
        "checks":[{"name":"new-check","result":"not_run"}]});
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "ACCEPTANCE_EVIDENCE_MISSING"
    );
    let prior = json!({"kind":"carried","producer":"synthetic independent observer",
        "target":"original scoped input","sha256":Digest::hash(b"known retained evidence")});
    args["acceptance_evidence"] =
        json!([{"item":0,"evidence_refs":[prior]},{"item":0,"limitation":"Duplicate"}]);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "INVALID_INPUT"
    );
    args["acceptance_evidence"] = json!([{"item":0,"evidence_refs":[prior]},
        {"item":1,"observation":"installed","limitation":"No synthetic installation"}]);
    assert_eq!(
        denied(case.command(0, "work_submit", args.clone()).await),
        "ACCEPTANCE_EVIDENCE_MISSING"
    );
    args["acceptance_evidence"] = json!([{"item":0,"evidence_refs":[prior]},
        {"item":1,"evidence_refs":[{"kind":"check","name":"new-check"}],"limitation":"This check did not run."}]);
    let submitted = case.command(0, "work_submit", args).await.unwrap();
    let evidence = manifest(&case, &submitted).await["evidence"].clone();
    assert_eq!(
        evidence["acceptance_evidence"][0]["evidence_refs"][0],
        prior
    );
    assert_eq!(evidence["checks"][0]["result"], "not_run");
}

pub(crate) async fn return_never_reacquires_a_conflicting_file() {
    let case = Case::new().await;
    let target = case.task("Returns with old file scope").await;
    let rival = case.task("Independent working file scope").await;
    let namespace = "synthetic-review-namespace";
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1)")
        .bind(namespace)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    let first = claim_file(&case, &target, 0, namespace, "/fixture/src").await;
    let submission = case
        .submit_evidence(
            &first,
            0,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let competitor = claim_file(&case, &rival, 2, namespace, "/fixture/src/file.txt").await;
    assert_conflicting_return(&case, &submission, &target, &competitor).await;
}

async fn claim_file(case: &Case, task: &Value, agent: usize, namespace: &str, path: &str) -> Value {
    use checklist_domain::authority::{Access, FileScope, VerifiedFiles, VerifiedHostFiles};

    let root = native_binding();
    let session = &case.agents[agent];
    let proof = VerifiedFiles::from_verified_host(VerifiedHostFiles {
        workspace: root.workspace_id,
        workspace_revision: 1,
        root_fingerprint: Digest::hash(b"approved-root")
            .as_bytes()
            .try_into()
            .unwrap(),
        session: session.issuer_id.clone(),
        generation: session.issuer_generation.parse().unwrap(),
        storage: namespace,
        root: "/fixture",
        files: vec![FileScope {
            storage_id: namespace.into(),
            canonical_path: path.into(),
            declared_path: path.into(),
            access: Access::Write,
        }],
    })
    .unwrap();
    let args = json!({"task_id":id(task),"expected_revision":task["revision"],"file_scopes":[{"path":path,"access":"write"}]});
    let mut db = case.fixture.pool.begin().await.unwrap();
    let prepared = prepare(&mut db, "work_claim", PROJECT, &args, Some(&proof))
        .await
        .unwrap();
    let work = authority::apply(
        &mut db,
        &prepared,
        "work_claim",
        &args,
        case.subject(agent),
        Some(&proof),
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
    work.outcome
}

pub(crate) async fn review_rubric_stays_pinned_until_next_claim() {
    let case = Case::new().await;
    set_rubric(&case, 2, json!(["image"])).await;
    let task = case.task("Pinned applied review requirement").await;
    let submission = case.submit(&task, 0).await;
    let review = case.review(&submission, 1).await;
    assert_eq!(review["review_requirement_snapshot"]["policy_revision"], 2);
    assert_eq!(
        review["review_requirement_snapshot"]["requirement"]["reject_bar"],
        " Reject supported unmet requirements. "
    );

    assert_pinned_rubric_gap(&case, &review).await;
    require_rubric_on_fresh_claim(&case, &review, &submission).await;
}

pub(crate) async fn source_reference_names_the_exact_verified_capture() {
    let case = Case::new().await;
    let config = json!({"policy":{"review_requirements":{"default":{
        "checks":[],"reject_bar":"Reject proven defects.","required_evidence_types":["source_capture"]
    }}}});
    sqlx::query("UPDATE checklist.projects SET details=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(config)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    let task = case.task("Immutable source descriptor").await;
    let claim = case.claim(&task, 0).await;
    let capture = "synthetic-verified-capture";
    let sha = Digest::hash(b"exact synthetic capture descriptor");
    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,
      parent_id,state,created_at,details) VALUES($1,$2,$3,'source_capture',1,$4,'verified',statement_timestamp(),$5)")
        .bind(capture).bind(PROJECT).bind(id(&task)).bind(id(&claim))
        .bind(json!({"sha256":sha,"instruction_refs":[]})).execute(&case.fixture.pool).await.unwrap();
    let submitted = case
        .submit_evidence(
            &claim,
            0,
            json!({"kind":"source","source_capture":{"capture_id":capture}}),
        )
        .await
        .unwrap();
    let review_claim = case.review(&submitted, 1).await;
    let mut pass = case.pass_input(&review_claim, 1).await;
    assert_eq!(
        denied(case.command(1, "review_record", pass.clone()).await),
        "REVIEW_EVIDENCE_MISSING"
    );
    pass["review_assessment"]["evidence_refs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source_capture_id":"different-capture","sha256":sha}));
    assert_eq!(
        denied(case.command(1, "review_record", pass.clone()).await),
        "REVIEW_TARGET_MISMATCH"
    );
    pass["review_assessment"]["evidence_refs"][1]["source_capture_id"] = json!(capture);
    let result = case.command(1, "review_record", pass).await.unwrap();
    assert_eq!(result["completion"]["completed"], true);
}

async fn assert_conflicting_return(
    case: &Case,
    submission: &Value,
    target: &Value,
    competitor: &Value,
) {
    let review = case.review(submission, 1).await;
    let mut args = verdict(&review, "blocked");
    args["blocked_on"] = json!("implementation");
    args["reason"] = json!("Former holder needs additional scoped research");
    let verdict = case.command(1, "review_record", args).await.unwrap();
    assert_eq!(verdict["implementation_return"]["code"], "SCOPE_CONFLICT");
    assert_eq!(case.status(target).await, "queued");
    assert_eq!(attempt_field(case, competitor, "state").await, "active");
    assert!(case.ticket(id(target)).await["active_attempt_id"].is_null());
}

async fn require_rubric_on_fresh_claim(case: &Case, review: &Value, submission: &Value) {
    let mut release = auth(review);
    release["reason"] = json!("Return the review for a fresh claim");
    case.command(1, "work_release", release).await.unwrap();
    let fresh = case.review(submission, 2).await;
    assert_eq!(fresh["review_requirement_snapshot"]["policy_revision"], 3);
    let outcome = case
        .command(2, "review_record", case.pass_input(&fresh, 2).await)
        .await
        .unwrap();
    assert_eq!(outcome["completion"]["completed"], true);
}

async fn set_rubric(case: &Case, revision: i64, required: Value) {
    let rule = json!({"review_requirements":{"default":{
        "checks":[{"id":"signature","text":"Inspect the selected target."}],
        "reject_bar":" Reject supported unmet requirements. ",
        "required_evidence_types":required
    }}});
    sqlx::query("UPDATE checklist.projects SET policy_revision=$2,details=jsonb_build_object('policy',$3::jsonb) WHERE id=$1")
        .bind(PROJECT).bind(revision).bind(rule).execute(&case.fixture.pool).await.unwrap();
}

async fn assert_pinned_rubric_gap(case: &Case, review: &Value) {
    let input = case.pass_input(review, 1).await;
    set_rubric(case, 3, json!(["reviewer_report"])).await;
    let output = case.command(1, "review_record", input).await;
    match output {
        Err(ReadError::Rule("REVIEW_EVIDENCE_MISSING", details)) => {
            assert_eq!(details["missing_evidence_types"], json!(["image"]));
        }
        other => panic!("expected the applied rubric gap, got {other:?}"),
    }
    assert_eq!(attempt_field(case, review, "state").await, "active");
}

#[path = "schema_behaviour.rs"]
mod schema_behaviour;
pub(crate) use schema_behaviour::{
    assessment_references_and_reason, legacy_playtest_draft, playtest_cited_files,
    release_set_requires_exact_observed_members,
    review_draft_with_reason, reviewer_report_uses_exact_finalized_upload,
};
