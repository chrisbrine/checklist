use super::*;

pub(crate) async fn transfer() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "transfer", false, false).await;
    let (initial, taken, old_token) = take_over(&c).await;
    let (accepted, retained, offer_retains, handoff_refusal) = check_handoff(&c, &taken).await;
    let delivered = &taken["takeover_notices"][0]["deliveries"][0];
    assert_eq!(c.history(&initial).await["state"], "taken_over");
    assert_eq!(accepted["handoff_context"], "Ready to continue");
    assert_eq!(accepted["file_scopes"][0]["path"], "/shared/transfer");
    json!({"new_holder":taken["session_id"]==c.session(1),"old_token":old_token,
       "holder_notice":delivered["recipient_session_id"]==c.session(0) && delivered["state"]=="queued",
       "offer_retains":offer_retains,"handoff_target":accepted["session_id"]==c.session(2),
       "handoff_source":c.history(&taken).await["state"],"handoff_refusal":handoff_refusal,
       "retained_units":retained["lane_scopes"][0]["units"],"handoff_units":accepted["lane_scopes"][0]["units"],
       "handoff_holder_kept":accepted["task"]["active_attempt_id"]==accepted["id"]})
}

pub(crate) async fn recovery() -> Value {
    let mut c = Case::new().await;
    c.ticket(PROJECT, "recovery", false, false).await;
    let first = c.claim(0, PROJECT, "recovery", None).await.unwrap();
    super::stale_claim::reenroll_with_changed_role(&mut c).await;
    let mut check = holder(&first);
    check["progress"] = json!("Old token");
    let stale = denied(c.command(0, PROJECT, "work_checkpoint", check, None).await);
    let mut recover = json!({"task_id":"recovery","expected_revision":2,
        "reason":"Verified stop","action":"confirm_stopped_revoke","attempt_id":id(&first)});
    let no_stop = denied(
        c.command(1, PROJECT, "work_recover", recover.clone(), None)
            .await,
    );
    recover["observation_refs"] = json!(["process-stop"]);
    recover["file_state_refs"] = json!(["inspected"]);
    let recovered = c
        .command(1, PROJECT, "work_recover", recover.clone(), None)
        .await
        .unwrap();
    recover["expected_revision"] = json!(3);
    let ended = denied(c.command(1, PROJECT, "work_recover", recover, None).await);
    assert_recovered_file_history(&c, &first).await;
    json!({"stale_generation":stale,"no_stop":no_stop,"status":recovered["status_category"],"ended":ended})
}

/// CL-628: an agent `work_recover` without `action` or `reason` keeps its
/// earlier replies. A ticket with no active attempt comes back unchanged; on
/// an active attempt a missing reason is an input refusal and a missing
/// action asks for the recovery action.
pub(crate) async fn recovery_without_action_or_reason() {
    let c = Case::new().await;
    assert_idle_recovery_unchanged(&c).await;
    assert_held_recovery_guidance(&c).await;
}

async fn assert_idle_recovery_unchanged(c: &Case) {
    c.ticket(PROJECT, "idle", false, false).await;
    let idle = json!({"task_id":"idle","expected_revision":1});
    let unchanged = c
        .command(1, PROJECT, "work_recover", idle.clone(), None)
        .await
        .unwrap();
    assert_eq!(unchanged["revision"], 1);
    assert_eq!(unchanged["status_category"], "queued");
    assert!(unchanged["active_attempt_id"].is_null());
    let mut reasoned = idle;
    reasoned["reason"] = json!("Nothing to recover");
    let still = c.command(1, PROJECT, "work_recover", reasoned, None).await;
    assert_eq!(still.unwrap(), unchanged);
}

async fn assert_held_recovery_guidance(c: &Case) {
    c.ticket(PROJECT, "held", false, false).await;
    let held = c.claim(0, PROJECT, "held", None).await.unwrap();
    let mut recover = json!({"task_id":"held","expected_revision":2});
    let bare = c.command(1, PROJECT, "work_recover", recover.clone(), None);
    assert_eq!(denied(bare.await), "INVALID_INPUT");
    recover["reason"] = json!("Verified stop");
    let no_action = c.command(1, PROJECT, "work_recover", recover.clone(), None);
    assert_eq!(denied(no_action.await), "RECOVERY_REQUIRED");
    recover["action"] = json!("mark_uncertain");
    let uncertain = c.command(1, PROJECT, "work_recover", recover, None);
    assert_eq!(denied(uncertain.await), "RECOVERY_REQUIRED");
    assert_eq!(c.history(&held).await["state"], "active");
}

pub(crate) async fn closure() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "close", false, false).await;
    let initial = c
        .claim(
            0,
            PROJECT,
            "close",
            Some(&c.proof(0, "/shared/closure", "/shared/closure")),
        )
        .await
        .unwrap();
    let agent = &c.agents[0];
    let mut proof = NativeClosure {
        project: PROJECT,
        session: c.session(0),
        generation: agent.session.issuer_generation.parse().unwrap(),
        installation: &agent.binding.native_installation,
        domain: &agent.binding.binding_scope,
        provider: &agent.binding.provider,
        process_state: "gone",
        registry_digest: Some("fixture-observation"),
        basis: ClosureBasis::ProcessAndRegistry {
            registry_state: "unknown",
        },
    };
    let unproven = denied(c.close(&proof).await);
    proof.basis = ClosureBasis::ProcessAndRegistry {
        registry_state: "absent",
    };
    assert_running_source_keeps_reservation(&c, &proof, &initial, agent).await;
    let (closed, category, pickup) = close_and_pick_up(&c, &proof).await;
    json!({"unproven":unproven,"ended":closed["state"]=="ended","released":closed["released_attempt_ids"]==json!([id(&initial)]),
        "queued":category==("queued".into(),None),"pickup":pickup["task"]["status_category"]})
}

pub(crate) async fn target_and_prerequisites() -> Value {
    let c = Case::new().await;
    for task in ["dependent", "prerequisite", "review-item", "wrong"] {
        c.ticket(PROJECT, task, false, false).await;
    }
    sqlx::query("INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
         VALUES($1,'prereq',1,'dependent','prerequisite','depends_on',true,'active')")
        .bind(PROJECT).execute(&c.fixture.pool).await.unwrap();
    let prerequisite = denied(c.claim(0, PROJECT, "dependent", None).await);
    sqlx::query(
        "UPDATE checklist.relations SET required=false WHERE project_id=$1 AND id='prereq'",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let ordering = c.claim(0, PROJECT, "dependent", None).await.unwrap();
    seed_review_targets(&c).await;
    let mut args = json!({"task_id":"review-item","expected_revision":1,"phase":"review","gate":"review",
        "target_manifest_id":"other-target","review_request_id":"other-request"});
    let target = denied(
        c.command(1, PROJECT, "work_claim", args.clone(), None)
            .await,
    );
    args["review_request_id"] = json!("request");
    args["target_manifest_id"] = json!("target");
    let contributor = denied(
        c.command(0, PROJECT, "work_claim", args.clone(), None)
            .await,
    );
    let review = c
        .command(1, PROJECT, "work_claim", args, None)
        .await
        .unwrap();
    json!({"required":prerequisite,"ordering_only":ordering["task"]["status_category"],
        "wrong_target":target,"contributor":contributor,"review":review["task"]["status_category"]})
}

async fn take_over(c: &Case) -> (Value, Value, &'static str) {
    let initial = c
        .command(
            0,
            PROJECT,
            "work_claim",
            json!({"task_id":"transfer","expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]}),
            Some(&c.proof(0, "/shared/transfer", "/shared/transfer")),
        )
        .await
        .unwrap();
    assert_eq!(
        denied(
            c.command(
                1,
                PROJECT,
                "work_takeover",
                json!({"task_id":"transfer","expected_revision":2}),
                None
            )
            .await
        ),
        "INVALID_INPUT"
    );
    let taken = c.command(1,PROJECT,"work_takeover",
        json!({"task_id":"transfer","expected_revision":2,"reason":"Earlier holder unavailable"}),None).await.unwrap();
    let mut check = holder(&initial);
    check["progress"] = json!("Late update");
    let old_token = denied(c.command(0, PROJECT, "work_checkpoint", check, None).await);
    (initial, taken, old_token)
}

async fn check_handoff(c: &Case, taken: &Value) -> (Value, Value, bool, &'static str) {
    let mut args = holder(taken);
    args["target_session_id"] = json!(c.session(2));
    args["summary"] = json!("Ready to continue");
    let offer = c
        .command(1, PROJECT, "work_handoff_offer", args, None)
        .await
        .unwrap();
    let offer_retains = c.history(taken).await["state"] == "active";
    let accept = json!({"offer_id":id(&offer)});
    assert_eq!(
        denied(
            c.command(3, PROJECT, "work_handoff_accept", accept.clone(), None)
                .await
        ),
        "STALE_CLAIM"
    );
    c.set_worker_lane_capacity(2).await;
    let handoff_refusal = denied(
        c.command(2, PROJECT, "work_handoff_accept", accept.clone(), None)
            .await,
    );
    let mut checkpoint = holder(taken);
    checkpoint["progress"] = json!("Still holding the lane after refusal");
    let retained = c
        .command(1, PROJECT, "work_checkpoint", checkpoint, None)
        .await
        .unwrap();
    c.set_worker_lane_capacity(3).await;
    let accepted = c
        .command(2, PROJECT, "work_handoff_accept", accept, None)
        .await
        .unwrap();
    (accepted, retained, offer_retains, handoff_refusal)
}

async fn assert_running_source_keeps_reservation(
    c: &Case,
    proof: &NativeClosure<'_>,
    initial: &Value,
    agent: &Agent,
) {
    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,details)
        VALUES('source-run',$1,'close','source_execution',1,$2,'running','{}')")
        .bind(PROJECT).bind(id(initial)).execute(&c.fixture.pool).await.unwrap();
    let held = c.close(proof).await.unwrap();
    assert_eq!(held["pending_attempt_ids"], json!([id(initial)]));
    let auth = c
        .fixture
        .service
        .authenticate(&agent.session.access_token, Audience::Agent)
        .await;
    assert!(
        auth.is_err(),
        "old generation access must stop before reservations are free"
    );
}

async fn close_and_pick_up(
    c: &Case,
    proof: &NativeClosure<'_>,
) -> (Value, (String, Option<String>), Value) {
    sqlx::query("UPDATE checklist.workflow_records SET state='stopped' WHERE id='source-run'")
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    let closed = c.close(proof).await.unwrap();
    let category: (String, Option<String>) = sqlx::query_as(
        "SELECT status_id::text,active_attempt_id::text FROM checklist.tickets
        WHERE project_id=$1 AND id='close'",
    )
    .bind(PROJECT)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    let pickup = c
        .command(
            1,
            PROJECT,
            "work_claim",
            json!({"task_id":"close","expected_revision":3}),
            Some(&c.proof(1, "/shared/closure", "/shared/closure")),
        )
        .await
        .unwrap();
    assert!(
        c.close(proof).await.unwrap()["released_attempt_ids"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    (closed, category, pickup)
}

async fn assert_recovered_file_history(c: &Case, first: &Value) {
    assert_eq!(c.history(first).await["state"], "revoked");
    sqlx::query("INSERT INTO checklist.historical_file_scopes(project_id,attempt_id,ordinal,canonical_path,declared_path,permission)
         VALUES($1,$2,0,'/unavailable/old-root/file','/unavailable/old-root/link','write')")
        .bind(PROJECT).bind(id(first)).execute(&c.fixture.pool).await.unwrap();
    let history = c.history(first).await;
    assert_eq!(
        history["file_scopes"][0]["path"],
        "/unavailable/old-root/file"
    );
    assert_eq!(
        history["file_scopes"][0]["declared_path"],
        "/unavailable/old-root/link"
    );
}

pub(super) async fn seed_review_targets(c: &Case) {
    for (task, m, r) in [
        ("review-item", "target", "request"),
        ("wrong", "other-target", "other-request"),
    ] {
        sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
            VALUES($1,$2,1,$3,sha256('fixture'),1,statement_timestamp())")
            .bind(PROJECT).bind(m).bind(task).execute(&c.fixture.pool).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET status_id='review',current_manifest_id=$3 WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(task).bind(m).execute(&c.fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
            VALUES($1,$2,1,$3,$4,'review','queued',statement_timestamp())")
            .bind(PROJECT).bind(r).bind(task).bind(m).execute(&c.fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.manifest_contributors(project_id,manifest_id,ordinal,session_id,snapshot)
        VALUES($1,'target',0,$2,'{}')").bind(PROJECT).bind(c.session(0)).execute(&c.fixture.pool).await.unwrap();
}
