use super::*;

mod draft_compatibility;
pub(crate) use draft_compatibility::{legacy_playtest_draft, review_draft_with_reason};

pub(crate) async fn playtest_cited_files() {
    let case = Case::new().await;
    let task = case.task("Synthetic Playtest").await;
    let (review, files) = playtest_review(&case, &task).await;
    let mut pass = case.pass_input(&review, 1).await;
    let acceptance = &mut pass["review_assessment"]["acceptance"][0];
    acceptance["evidence_refs"] = json!([files[0]]);
    acceptance["result"] = json!("not_applicable");
    pass["retain_cited_files"] = true.into();
    assert_eq!(
        denied(case.command(1, "review_record", pass.clone()).await),
        "REVIEW_ASSESSMENT_INCOMPLETE"
    );
    assert_holds(&case, &task, &[]).await;
    pass["review_assessment"]["acceptance"][0]["result"] = json!("pass");
    pass["checks"] = json!([{"name":"Replay log","result":"passed","evidence_refs":[
        pass["review_assessment"]["evidence_refs"][0], files[2]
    ]}]);
    let reviewed = case.command(1, "review_record", pass).await.unwrap();
    assert_eq!(
        reviewed["retained_artifact_refs"],
        json!([files[0], files[2]])
    );
    let mut expected = [0, 2].map(|index| files[index]["artifact_id"].as_str().unwrap());
    expected.sort_unstable();
    assert_holds(&case, &task, &expected).await;
}

async fn playtest_review(case: &Case, task: &Value) -> (Value, Vec<Value>) {
    set_acceptance(case, task, "playtest").await;
    let claim = case.claim(task, 0).await;
    let files = playtest_files(case, &claim).await;
    let submitted = submit_playtest(case, &claim, &files).await;
    (case.review(&submitted, 1).await, files)
}

async fn set_acceptance(case: &Case, task: &Value, kind: &str) {
    sqlx::query(
        "UPDATE checklist.tickets SET kind=$3,details=details || $4
                 WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(task))
    .bind(kind)
    .bind(json!({"acceptance":["Observe the expected outcome"]}))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

async fn playtest_files(case: &Case, claim: &Value) -> Vec<Value> {
    let mut files = Vec::new();
    for role in ["scenario", "build", "log", "state", "screenshot"] {
        let input = json!({"title":role,"body":format!("Synthetic fixture for {role}")});
        let bytes = review::report_input(&input).unwrap();
        let upload = case.uploaded_report(claim, 0, &bytes).await;
        let artifact: String =
            sqlx::query_scalar("SELECT object_id::text FROM checklist.uploads WHERE id=$1")
                .bind(upload)
                .fetch_one(&case.fixture.pool)
                .await
                .unwrap();
        files.push(json!({"artifact_id":artifact,"sha256":bytes.digest}));
    }
    files
}

async fn submit_playtest(case: &Case, claim: &Value, files: &[Value]) -> Value {
    let mut build = files[1].clone();
    build["build_id"] = json!("fixture-build");
    build["version"] = json!("1");
    build["platform"] = json!("macos");
    let mut args = auth(claim);
    args["acceptance_revision"] = 1.into();
    args["acceptance_evidence"] = json!([{"item":0,"limitation":"Synthetic fixture"}]);
    args["evidence_manifest"] = json!({"kind":"artifact","playtest_bundle":{
        "scenario":files[0],"build":build,"log":files[2],
        "state_files":[files[3]],"screenshots":[files[4]]
    }});
    case.command(0, "work_submit", args).await.unwrap()
}

async fn assert_holds(case: &Case, task: &Value, expected: &[&str]) {
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.attachments WHERE project_id=$1 AND task_id=$2
         AND keep_original ORDER BY id",
    )
    .bind(PROJECT)
    .bind(id(task))
    .fetch_all(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(held, expected);
}

pub(crate) async fn assessment_references_and_reason() {
    let case = Case::new().await;
    let claim = decision_claim(&case).await;
    let (mut args, hash) = decision_judgment(&case, &claim).await;
    assert_eq!(
        denied(case.command(1, "review_record", args.clone()).await),
        "REVIEW_ASSESSMENT_INCOMPLETE"
    );
    args["verdict"] = json!("reject");
    args["reason"] = json!("The selected decision does not support the requested outcome.");
    let mut wrong = args.clone();
    wrong["review_assessment"]["evidence_refs"][1]["decision_sha256"] =
        json!(Digest::hash(b"other"));
    assert_eq!(
        denied(case.command(1, "review_record", wrong).await),
        "REVIEW_TARGET_MISMATCH"
    );
    assert_mixed_decision_refs_refused(&case, &args, &hash).await;
    assert_long_rationales_refused(&case, &args).await;
    args["review_assessment"]["acceptance"][0]["rationale"] = json!("é".repeat(4_000));
    args["findings"] = json!([{"client_ref":"advice","severity":"advice","description":"Needs follow-up",
        "evidence_refs":[{"decision_sha256":hash}]}]);
    let result = case
        .command(1, "review_record", args.clone())
        .await
        .unwrap();
    assert_eq!(result["reason"], args["reason"]);
    assert_eq!(
        result["review_assessment"]["acceptance"][0]["result"],
        "blocked"
    );
    assert_eq!(
        result["review_assessment"]["acceptance"][0]["rationale"],
        args["review_assessment"]["acceptance"][0]["rationale"]
    );
    assert_severity_aliases(&case, &result["findings"][0]).await;
}

async fn assert_mixed_decision_refs_refused(case: &Case, args: &Value, hash: &Value) {
    let mixed = json!({"decision_sha256":hash,"artifact_id":Uuid::new_v4().to_string(),
        "sha256":Digest::hash(b"bogus attachment")});
    let mut places = [args.clone(), args.clone(), args.clone()];
    places[0]["review_assessment"]["evidence_refs"][1] = mixed.clone();
    places[1]["review_assessment"]["acceptance"][0]["evidence_refs"] = json!([mixed.clone()]);
    places[2]["findings"] = json!([{"client_ref":"mixed","severity":"advice",
        "description":"Mixed reference","evidence_refs":[mixed]}]);
    for input in places {
        let err = case.command(1, "review_record", input).await.unwrap_err();
        let ReadError::Rule("INVALID_INPUT", details) = err else {
            panic!("{err:?}");
        };
        assert_eq!(details["field"], "evidence_refs[].decision_sha256");
    }
}

async fn assert_long_rationales_refused(case: &Case, args: &Value) {
    for rationale in ["a".repeat(12_000), format!("{}a", "é".repeat(4_000))] {
        let mut too_long = args.clone();
        too_long["review_assessment"]["acceptance"][0]["rationale"] = json!(rationale);
        assert_eq!(
            denied(case.command(1, "review_record", too_long).await),
            "INVALID_INPUT"
        );
    }
}

async fn decision_claim(case: &Case) -> Value {
    let task = case.task("Decision assessment").await;
    set_acceptance(case, &task, "question").await;
    let attempt = case.claim(&task, 0).await;
    let mut submit = auth(&attempt);
    submit["acceptance_revision"] = 1.into();
    submit["acceptance_evidence"] = json!([{"item":0,"limitation":"Synthetic decision"}]);
    submit["evidence_manifest"] =
        json!({"kind":"decision","decision":{"text":"Synthetic decision"}});
    let submitted = case.command(0, "work_submit", submit).await.unwrap();
    case.review(&submitted, 1).await
}

async fn decision_judgment(case: &Case, claim: &Value) -> (Value, Value) {
    let mut args = case.pass_input(claim, 1).await;
    let hash = json!(Digest::hash(b"Synthetic decision"));
    let decision = json!({"decision_sha256":hash});
    args["review_assessment"]["evidence_refs"]
        .as_array_mut()
        .unwrap()
        .push(decision.clone());
    args["review_assessment"]["acceptance"][0]["evidence_refs"] = json!([decision]);
    args["review_assessment"]["acceptance"][0]["result"] = json!("blocked");
    (args, hash)
}

async fn assert_severity_aliases(case: &Case, finding: &Value) {
    let mut revision = finding["revision"].clone();
    for alias in [
        "critical", "high", "normal", "low", "info", "blocker", "major", "minor",
    ] {
        for (input, expected) in [(alias, "blocking"), ("advice", "advice")] {
            let output = case.command(1, "finding_severity_set", json!({
                "finding_id":id(finding),"severity":input,"reason":"Synthetic severity change",
                "expected_revision":revision,
            })).await.unwrap();
            assert_eq!(output["severity"], expected);
            revision = output["revision"].clone();
        }
    }
}

pub(crate) async fn reviewer_report_uses_exact_finalized_upload() {
    let case = Case::new().await;
    let task = case.task("Report binding").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let bound = attach_measured_report(&case, &claim).await;
    assert_measures_context(&case, &task, &bound).await;
    assert_eq!(bound["target_manifest_id"], submitted["manifest_id"]);
    assert_bound_report_findings(&case, &claim, &bound).await;
    let history = measures_context(&case, &task).await;
    assert_eq!(history["snapshots"][0]["source_id"], bound["id"]);
    assert_eq!(history["warnings"], json!([]));
}

async fn attach_measured_report(case: &Case, claim: &Value) -> Value {
    let mut args = auth(claim);
    args["title"] = json!("Synthetic reviewer report");
    args["body"] = json!("Exact managed report body");
    args["measures"] = json!([{"name":"latency","unit":"ms","limit":20,"before":25,"after":21}]);
    let report = review::report_input(&args).unwrap();
    let (right, changed) = reject_stale_report_uploads(case, claim, &args, &report).await;
    let bound = case.attach_report(1, &args, right).await.unwrap();
    assert_eq!(bound["sha256"], json!(report.digest));
    assert_ne!(
        report.digest,
        Digest::hash(args["body"].as_str().unwrap().as_bytes())
    );
    assert_eq!(bound["measures"], args["measures"]);
    assert_report_immutability(case, &args, &bound, right, changed).await;
    bound
}

async fn assert_report_immutability(
    case: &Case,
    args: &Value,
    bound: &Value,
    right: Uuid,
    mut changed: Value,
) {
    assert_eq!(&case.attach_report(1, args, right).await.unwrap(), bound);
    let mut other_measure = args.clone();
    other_measure["measures"][0]["after"] = 19.into();
    assert_eq!(
        denied(case.attach_report(1, &other_measure, right).await),
        "EVIDENCE_STALE"
    );
    changed["body"] = args["body"].clone();
    changed["title"] = json!("Different attribution");
    let mismatch = denied(case.attach_report(1, &changed, right).await);
    assert_eq!(mismatch, "REVIEW_TARGET_MISMATCH");
}

async fn assert_measures_context(case: &Case, task: &Value, report: &Value) {
    let data = measures_context(case, task).await;
    assert_eq!(data["advisory_only"], true);
    assert_eq!(data["truncated"], false);
    let row = &data["snapshots"][0];
    assert_eq!(row["source_id"], report["id"]);
    assert_eq!(row["measures"], report["measures"]);
    assert_eq!(row["sha256"], report["sha256"]);
    assert_eq!(row["author_session_id"], case.agents[1].issuer_id);
    assert_eq!(
        data["warnings"][0],
        json!({
            "name":"latency","unit":"ms","after":21,"limit":20,
            "source_id":report["id"],"manifest_id":report["target_manifest_id"]
        })
    );
}

async fn measures_context(case: &Case, task: &Value) -> Value {
    let context = case
        .fixture
        .service
        .workflow_read(
            &case.agents[1].access_token,
            Some(PROJECT),
            "task_context",
            &json!({"task_id":task["id"]}),
        )
        .await
        .unwrap();
    context["evidence_measures"].clone()
}

async fn assert_bound_report_findings(case: &Case, claim: &Value, bound: &Value) {
    let mut bad = verdict(claim, "reject");
    bad["findings"] = json!([{"client_ref":"f-bad","description":"Bad ref","evidence_refs":[{"artifact_id":"no-such-artifact","sha256":bound["sha256"]}]}]);
    let err = case.command(1, "review_record", bad).await.unwrap_err();
    assert!(
        matches!(err, checklist_store_projects::ReadError::Rule("REVIEW_TARGET_MISMATCH", ref details)
            if details["artifact_id"] == "no-such-artifact"),
        "{err:?}"
    );
    let mut ok = verdict(claim, "reject");
    ok["findings"] = json!([{"client_ref":"f-report","description":"Cited reviewer report","evidence_refs":[{"artifact_id":bound["artifact_id"],"sha256":bound["sha256"]}]}]);
    let recorded = case.command(1, "review_record", ok).await.unwrap();
    assert_eq!(recorded["findings"].as_array().unwrap().len(), 1);
}

pub(crate) async fn release_set_requires_exact_observed_members() {
    let case = Case::new().await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_build_object('policy',
        jsonb_build_object('release_set_holds',true)) WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let mut members = Vec::new();
    for title in ["Original release ticket", "Later release ticket"] {
        let task = case.task(title).await;
        let submission = case.submit(&task, 0).await;
        let claim = case.review(&submission, 1).await;
        let mut pass = case.pass_input(&claim, 1).await;
        pass["release_set"] = json!("synthetic release");
        pass["hold_reason"] = json!("Release the exact observed tickets together");
        let result = case.command(1, "review_record", pass).await.unwrap();
        assert_eq!(result["completion"]["waiting_for"], "RELEASE_SET");
        members.push((
            id(&task).to_owned(),
            case.ticket(id(&task)).await["revision"].clone(),
        ));
    }
    check_release_set_members(&case, &members).await;
}

async fn check_release_set_members(case: &Case, members: &[(String, Value)]) {
    reject_partial_release_map(case, members).await;
    set_project_brief(case, "Project brief requires refreshed release directions").await;
    let args = json!({"release_set":"synthetic release"});
    let err = case
        .command(0, "release_set_complete", args.clone())
        .await
        .unwrap_err();
    let ReadError::Rule("RELEASE_SET_NOT_READY", details) = err else {
        panic!("{err:?}");
    };
    let missing = details["not_ready"].as_array().unwrap();
    assert_eq!(missing.len(), members.len());
    let mut cursors = serde_json::Map::new();
    for (id, _) in members {
        let task = case.ticket(id).await;
        assert_eq!(task["status_category"], "review");
        assert!(
            missing
                .iter()
                .any(|row| { row["task_id"] == *id && row["code"] == "DIRECTION_CURSOR_REQUIRED" })
        );
        cursors.insert(id.clone(), json!(mint_cursor(case, &task, 0).await));
    }
    let result = case
        .command(
            0,
            "release_set_complete",
            json!({
                "release_set":args["release_set"],"direction_cursors":cursors
            }),
        )
        .await
        .unwrap();
    assert_eq!(result["completed_task_ids"].as_array().unwrap().len(), 2);
    for (task, _) in members {
        assert_eq!(case.ticket(task).await["status_category"], "done");
    }
}

async fn reject_partial_release_map(case: &Case, members: &[(String, Value)]) {
    let partial = serde_json::Map::from_iter(members[..1].iter().cloned());
    assert_eq!(
        denied(
            case.command(
                0,
                "release_set_complete",
                json!({"release_set":"synthetic release",
        "expected_task_revisions":partial})
            )
            .await
        ),
        "REVISION_CONFLICT"
    );
    for (task, _) in members {
        assert_eq!(case.ticket(task).await["status_category"], "review");
    }
}

async fn reject_stale_report_uploads(
    case: &Case,
    claim: &Value,
    args: &Value,
    report: &review::Report<'_>,
) -> (Uuid, Value) {
    let wrong_owner = case.uploaded_report(claim, 2, report).await;
    assert_eq!(
        denied(case.attach_report(1, args, wrong_owner).await),
        "EVIDENCE_STALE"
    );
    let right = case.uploaded_report(claim, 1, report).await;
    let mut changed = args.clone();
    changed["body"] = json!("Different reviewed bytes");
    assert_eq!(
        denied(case.attach_report(1, &changed, right).await),
        "EVIDENCE_STALE"
    );
    (right, changed)
}
