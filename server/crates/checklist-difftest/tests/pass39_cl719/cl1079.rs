//! Exercise the MCP projection through the live fixture, including a warm read.
use super::env::{Cl719Env, TASK_BUG, TASK_TAGGED, TASK_WORK};
use super::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};

async fn seed(env: &Cl719Env) {
    for statement in [
        r#"UPDATE checklist.projects SET details=jsonb_set(details,'{pinned_decisions,0,body}',
            to_jsonb(E'Local mode is default.\nKeep signed evidence.'::text)) WHERE id=$1"#,
        "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,state,created_at)
         VALUES($1,'parent',1,'cl719-task-bug','cl719-task-tagged','parent_child','active',now()),
               ($1,'prior',1,'cl719-task-tagged','cl719-task-work','follow_up_of','active',now()),
               ($1,'other',1,'cl719-task-tagged','cl719-task-planned','related_to','active',now())",
        r#"INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
           VALUES($1,'first',1,'cl719-task-tagged','implementation','submitted',now(),
             '{"final_report":"Reuse cached result."}')"#,
        r#"INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
           VALUES($1,'first-build',1,'cl719-task-tagged','first',decode(repeat('ef',32),'hex'),1,now(),
             '{"inspection_snapshots":[{"text":"HIDDEN_ATTACHMENT"}]}')"#,
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,closed_at)
         VALUES($1,'first-request',1,'cl719-task-tagged','first-build','review','reject',now(),now())",
        r#"INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at,details)
           VALUES($1,'failed',1,'cl719-task-tagged','first-request','first-build','reviewer','review','reject',now(),
             '{"review_requirement_snapshot":{"rule":"Original assessment"}}')"#,
        r#"INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,first_review_id,created_at,details)
           VALUES($1,'failure',1,'cl719-task-tagged','review','blocking','open','failed',now(),
             '{"description":"Stale cache.\nRetry when: the build changes.","evidence_refs":[{"artifact_id":"HIDDEN_ATTACHMENT"}]}'),
             ($1,'nonfinal',1,'cl719-task-tagged','review','blocking','open','failed',now(),
             '{"description":"Build failed.\nRetry when: obsolete.\nWithdrawn."}'),
             ($1,'repeated',1,'cl719-task-tagged','review','blocking','open','failed',now(),
             '{"description":"Build failed.\nRetry when: the cache is warm.\nCorrection follows.\nRetry when: the cache has been cleared."}')"#,
    ] {
        sqlx::query(statement).bind(PROJECT).execute(&env.fixture.pool).await.unwrap();
    }
}

async fn amend(env: &Cl719Env, mcp: &mut Mcp) -> Value {
    let cold = env
        .ok(
            mcp,
            "task_context",
            json!({"project_id":PROJECT,"task_id":TASK_TAGGED}),
        )
        .await;
    let (revision, mut pins): (i64, Value) = sqlx::query_as(
        "SELECT revision::bigint,details->'pinned_decisions' FROM checklist.projects WHERE id=$1",
    )
    .bind(PROJECT)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    pins[0]["body"] = json!("Use the server.\nKeep signed evidence.");
    pins[0]["supersedes_clause"] = json!({"line":1,"revision":1});
    let edit = env
        .ok(
            mcp,
            "project_edit",
            json!({"project_id":PROJECT,"expected_revision":revision,"pinned_decisions":pins}),
        )
        .await;
    assert_eq!(edit["command_outcome"], "succeeded");
    let versions = &cold["project"]["context_versions"];
    let warm = env
        .ok(
            mcp,
            "task_context",
            json!({"project_id":PROJECT,"task_id":TASK_TAGGED,"context_versions":versions}),
        )
        .await;
    let pin = &warm["project"]["pinned_decisions"][0];
    assert_eq!(pin["origin"], "agent");
    assert_eq!(pin["body"], pins[0]["body"]);
    assert_eq!(
        warm["current_context"]["pins"][0]["supersedes_clause"]["line"],
        1
    );
    let history = env
        .ok(
            mcp,
            "task_context",
            json!({"project_id":PROJECT,"task_id":TASK_TAGGED,
        "context_revision_id":pin["supersedes_clause"]["context_revision_id"]}),
        )
        .await;
    assert_eq!(
        history["historical_project_context"]["pinned_decisions"][0]["body"],
        "Local mode is default.\nKeep signed evidence."
    );
    assert_eq!(
        history["historical_project_context"]["pinned_decisions"][0]["origin"],
        "human_ui"
    );
    warm["project"]["context_versions"].clone()
}

fn assert_preview(handoff: &Value) {
    let view = &handoff["current_context"];
    assert_eq!(view["links"].as_array().unwrap().len(), 2);
    assert_eq!(view["links"][0]["task_id"], TASK_WORK);
    assert_eq!(view["links"][1]["task_id"], TASK_BUG);
    assert_eq!(view["pins"].as_array().unwrap().len(), 4);
    let pins = &handoff["facts"]["decisions"]["pinned_decisions"];
    assert_eq!(pins[3]["id"], "pin-sec");
    assert_eq!(pins[0]["origin"], "agent");
    assert!(!handoff.to_string().contains("Local mode is default"));
    assert!(!handoff.to_string().contains("HIDDEN_ATTACHMENT"));
    assert_eq!(handoff["authority_boundaries"]["transfers_approval"], false);
    assert_failure(view);
}

fn assert_failure(view: &Value) {
    let failed = &view["failed_attempts"][0];
    assert_eq!(failed["finding_id"], "failure");
    assert_eq!(failed["attempt_id"], "first");
    assert_eq!(failed["status"], "open_on_last_submission");
    assert_eq!(failed["approach"], "Reuse cached result.");
    assert_eq!(failed["reason"], "Stale cache.");
    assert_eq!(failed["evidence_sha256"], "ef".repeat(32));
    assert_eq!(failed["retry_when"], "the build changes.");
    assert!(view["reconsider_when"].is_string());
}

fn assert_retry_conditions(view: &Value) {
    let failures = &view["failed_attempts"];
    let withdrawn = &failures[1];
    assert_eq!(withdrawn["finding_id"], "nonfinal");
    assert_eq!(withdrawn["retry_when"], Value::Null);
    assert_eq!(withdrawn["reason"], "Build failed.\nWithdrawn.");
    let corrected = &failures[2];
    assert_eq!(corrected["finding_id"], "repeated");
    assert_eq!(corrected["retry_when"], "the cache has been cleared.");
    assert_eq!(corrected["reason"], "Build failed.\nCorrection follows.");
    assert!(!view.to_string().contains("the cache is warm."));
}

async fn handoffs(env: &Cl719Env, mcp: &mut Mcp) {
    let mut second = env.mcp(&env.worker_b);
    let args = json!({"project_id":PROJECT,"task_id":TASK_TAGGED});
    let ctx = env.ok(mcp, "task_context", args.clone()).await;
    let mut claim = env
        .ok(
            mcp,
            "work_claim",
            json!({"project_id":PROJECT,"task_id":TASK_TAGGED,
        "expected_revision":ctx["task"]["revision"],"direction_cursor":ctx["direction_cursor"]}),
        )
        .await;
    for i in 0..10 {
        let (from, to, target) = if i % 2 == 0 {
            (&mut *mcp, &mut second, &env.worker_b.issuer_id)
        } else {
            (&mut second, &mut *mcp, &env.folder_worker.issuer_id)
        };
        let preview = env
            .ok(
                from,
                "work_handoff_prepare",
                json!({"project_id":PROJECT,"task_id":TASK_TAGGED,
            "target_session_id":target}),
            )
            .await;
        assert_preview(&preview);
        assert_retry_conditions(&preview["current_context"]);
        assert_eq!(preview["current_claim"]["attempt_id"], claim["data"]["id"]);
        let mut offer_args = preview["recommended_action"]["arguments"].clone();
        offer_args["claim_token"] = claim["data"]["claim_token"].clone();
        let offer = env.ok(from, "work_handoff_offer", offer_args).await;
        let next = env
            .ok(
                to,
                "work_handoff_accept",
                json!({"project_id":PROJECT,"offer_id":offer["data"]["id"]}),
            )
            .await;
        assert_eq!(next["data"]["handoff_from_attempt_id"], claim["data"]["id"]);
        assert_eq!(next["data"]["session_id"], *target);
        let resume = env.ok(to, "work_resume", args.clone()).await;
        assert_retry_conditions(&resume["current_context"]);
        assert_eq!(resume["current_context"], preview["current_context"]);
        claim = next;
    }
    env.ok(
        mcp,
        "work_release",
        json!({"project_id":PROJECT,"attempt_id":claim["data"]["id"],
        "claim_token":claim["data"]["claim_token"],"reason":"Finished the handoff replay"}),
    )
    .await;
}

async fn change_scope(env: &Cl719Env, mcp: &mut Mcp, args: &Value) {
    let sibling = env
        .ok(
            mcp,
            "work_handoff_prepare",
            json!({"project_id":PROJECT,"task_id":"cl719-task-planned"}),
        )
        .await;
    assert!(sibling["current_context"].get("failed_attempts").is_none());
    assert_eq!(sibling["current_context"]["links"], json!([]));
    for statement in [
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'moved','CL719-E2',1,'New Epic')",
        "UPDATE checklist.tickets SET epic_id='moved' WHERE project_id=$1 AND id='cl719-task-tagged'",
        "UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id='cl719-task-bug'",
        "UPDATE checklist.ticket_tags SET ticket_id='cl719-task-work' WHERE project_id=$1 AND ticket_id='cl719-task-tagged'",
    ] {
        sqlx::query(statement)
            .bind(PROJECT)
            .execute(&env.fixture.pool)
            .await
            .unwrap();
    }
    let moved = env.ok(mcp, "task_context", args.clone()).await;
    let context = &moved["current_context"];
    assert_eq!(context["epic"]["id"], "moved");
    assert_eq!(context["links"][1]["revision"], 2);
    assert_eq!(context["pins"].as_array().unwrap().len(), 3);
    assert!(!context.to_string().contains("pin-sec"));
    assert!(moved["project"]["pinned_decisions"].is_array());
}

async fn corrected(env: &Cl719Env, mcp: &mut Mcp) {
    let evidence = json!({"kind":"decision","artifact_refs":[],"acceptance_evidence":[],
        "decision":{"text":"Rebuild","sha256":Digest::hash(b"Rebuild")}});
    sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
        VALUES($1,'fixed',1,$2,$3,1,clock_timestamp(),$4)")
        .bind(PROJECT).bind(TASK_TAGGED).bind(Digest::canonical(&evidence).unwrap().as_bytes())
        .bind(json!({"evidence":evidence,"required_gates":["review"]})).execute(&env.fixture.pool).await.unwrap();
    for statement in [
        "UPDATE checklist.tickets SET current_manifest_id='fixed',status_id='review' WHERE project_id=$1 AND id=$2",
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
            VALUES($1,'recheck',1,$2,'fixed','review','queued',now())",
        "UPDATE checklist.relations SET state='removed' WHERE project_id=$1 AND target_task_id=$2",
    ] {
        sqlx::query(statement).bind(PROJECT).bind(TASK_TAGGED).execute(&env.fixture.pool).await.unwrap();
    }
    let recheck = env
        .ok(
            mcp,
            "review_context",
            json!({"project_id":PROJECT,"task_id":TASK_TAGGED,
        "review_request_id":"recheck","gate":"review","target_manifest_id":"fixed"}),
        )
        .await;
    let view = &recheck["current_context"];
    assert_eq!(view["links"].as_array().unwrap().len(), 1);
    assert_eq!(view["failed_attempts"][0]["manifest_id"], "first-build");
    assert_eq!(view["failed_attempts"][0]["status"], "prior_inputs");
    assert!(!view.to_string().contains("HIDDEN_ATTACHMENT"));
    sqlx::query(
        "UPDATE checklist.findings SET state='resolved' WHERE project_id=$1 AND first_review_id='failed'",
    )
    .bind(PROJECT)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}

async fn snapshot(env: &Cl719Env) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_array(to_jsonb(r),to_jsonb(m),
        (SELECT jsonb_agg(f.details ORDER BY f.id) FROM checklist.findings f
         WHERE f.project_id=r.project_id AND f.task_id=r.task_id AND f.first_review_id=r.id)) FROM checklist.reviews r
      JOIN checklist.manifests m ON m.project_id=r.project_id AND m.id=r.manifest_id
      WHERE r.project_id=$1 AND r.id='failed'",
    )
    .bind(PROJECT)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
async fn cl_1079_current_context() {
    let env = Cl719Env::new().await;
    seed(&env).await;
    let mut mcp = env.mcp(&env.folder_worker);
    let before = snapshot(&env).await;
    let versions = amend(&env, &mut mcp).await;
    handoffs(&env, &mut mcp).await;
    let args = json!({"project_id":PROJECT,"task_id":TASK_TAGGED,"context_versions":versions});
    let resume = env.ok(&mut mcp, "work_resume", args.clone()).await;
    assert_eq!(
        resume["current_context"]["failed_attempts"][0]["review_id"],
        "failed"
    );
    change_scope(&env, &mut mcp, &args).await;
    corrected(&env, &mut mcp).await;
    let fresh = env.ok(&mut mcp, "task_context", args.clone()).await;
    assert!(fresh["current_context"].get("failed_attempts").is_none());
    assert_eq!(
        fresh["current_context"]["links"].as_array().unwrap().len(),
        1
    );
    assert_eq!(before, snapshot(&env).await);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&env.folder_worker.issuer_id).execute(&env.fixture.pool).await.unwrap();
    let revoked = env.raw_rpc(&mut mcp, "task_context", args).await;
    assert!(revoked.get("error").is_some() || revoked["result"]["isError"] == true);
    assert!(!revoked.to_string().contains("current_context"));
}
