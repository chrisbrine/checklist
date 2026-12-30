use super::identity_fixture::PROJECT;
use super::schema_contract::{
    assert_writer_hold, seed_triage, serve, service_info, service_info_as,
};
use super::service::{Case, TASK, success};
use checklist_store_runtime::native_handoff::START;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLOSURE: &str = "fixture-closure";

#[checklist_test_pg::pg_test]
async fn service_info_answers_during_an_exclusive_admission_hold() {
    let case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    let (url, server) = serve(&case).await;
    let hold = checklist_store_core::begin_exclusive(&case.db.pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let asked = Instant::now();
    let info = service_info(&url, &case, json!({"project_id":PROJECT})).await;
    assert!(
        asked.elapsed() < Duration::from_millis(1400),
        "waited on the fence"
    );
    assert_eq!(info["caller"]["project_id"], PROJECT, "{info}");
    assert_eq!(
        info["caller"]["orchestrated_triage"]["triage_id"],
        "handoff-triage"
    );
    assert_writer_hold(&info);
    let notes = &info["_checklist"]["pending_notes"]["status"];
    assert_eq!(notes, "unavailable", "{info}");
    hold.rollback().await.unwrap();
    server.abort();
}

#[checklist_test_pg::pg_test]
async fn recovery_lists_a_verified_resumption_with_notice_bodies() {
    let mut case = Case::new("codex_desktop").await;
    let session = case.starter.issuer_id.clone();
    seed_closure(&case, &session).await;
    case.starter = case.db.agent(&case.key, &case.machine, &case.binding).await;
    let (url, server) = serve(&case).await;
    let first = service_info(&url, &case, json!({"project_id":PROJECT})).await;
    let summary = &first["native_recovery"][0];
    assert_eq!(summary["summary_id"], format!("{CLOSURE}:2"), "{first}");
    assert_eq!(summary["session_id"], session);
    assert_eq!(summary["native_closure_ref"], CLOSURE);
    assert!(summary["closed_at"].is_string() && summary["resumed_at"].is_string());
    assert_eq!(summary["claims_restored"], false);
    assert_eq!(summary["reading_is_acknowledgment"], false);
    assert_eq!(summary["recovery_required_orchestrations"], json!([]));
    let claim = &summary["released_claims"][0];
    assert_eq!(claim["attempt_id"], "closed-attempt");
    assert_eq!(
        (&claim["key"], &claim["title"]),
        (&json!("ID-1"), &json!("Fixture ticket"))
    );
    assert_eq!(claim["reason"], "Verified native closure.");
    assert!(claim["released_at"].is_string() && claim["recovery_step"].is_string());
    let notice = &summary["fenced_notices"][0];
    assert_eq!(notice["delivery_id"], "closed-delivery");
    assert_eq!(notice["message_id"], "closed-note");
    assert_eq!(notice["body"], "Pick this up after the restart.");
    assert_eq!(notice["subject"]["key"], "ID-1");
    assert_eq!(notice["state"], "fenced");
    assert!(notice["created_at"].is_string());
    let again = service_info(&url, &case, json!({"project_id":PROJECT})).await;
    assert_eq!(again["native_recovery"], first["native_recovery"]);
    let (other, _) = case.enroll(Uuid::new_v4()).await;
    let foreign = service_info_as(&url, &other.access_token, json!({"project_id":PROJECT})).await;
    assert_eq!(foreign["native_recovery"], json!([]), "{foreign}");
    server.abort();
}

#[checklist_test_pg::pg_test]
async fn binding_only_reenrollment_reports_the_recovery_required_orchestration() {
    let mut case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    reenroll(&mut case).await;
    let (url, server) = serve(&case).await;
    let info = service_info(&url, &case, json!({"project_id":PROJECT})).await;
    let caller = &info["caller"]["orchestrated_triage"];
    assert_eq!(
        caller["orchestration_connection"], "recovery_required",
        "{info}"
    );
    let summary = &info["native_recovery"][0];
    assert_eq!(summary["native_closure_ref"], Value::Null, "{info}");
    assert_eq!(summary["closed_at"], Value::Null);
    assert!(summary["resumed_at"].is_string(), "{summary}");
    let orchestration = &summary["recovery_required_orchestrations"][0];
    assert_eq!(orchestration["triage_id"], "handoff-triage");
    assert_eq!(orchestration["key"], "H-T1");
    assert_eq!(orchestration["title"], "Review batch");
    assert_eq!(orchestration["orchestration_id"], "handoff-orchestration");
    assert_eq!(
        orchestration["expected_revision"],
        caller["expected_revision"]
    );
    assert_eq!(
        orchestration["orchestration_connection"],
        "recovery_required"
    );
    assert!(
        orchestration["recovery_required_at"].is_string(),
        "{orchestration}"
    );
    assert_eq!(orchestration["recovery_step"], caller["recovery_step"]);
    assert!(
        !orchestration["recovery_step"]
            .as_str()
            .unwrap()
            .contains("with a new command ID")
    );
    server.abort();
}

#[checklist_test_pg::pg_test]
async fn codex_preparation_guides_an_ungrouped_dispatcher() {
    let case = Case::new("codex_desktop").await;
    let reply = start(&case).await;
    let membership = &reply["triage_membership"];
    assert_eq!(membership["state"], "none", "{reply}");
    let start = &membership["start_command"];
    assert_eq!(start["method"], "triage_orchestrate");
    assert_eq!(
        start["arguments"],
        json!({"project_id":PROJECT,"action":"start"})
    );
    let add = &membership["add_command"]["arguments"];
    assert_eq!(add["group_id"], "<triage_id from start_command>");
    assert_eq!(add["expected_revision"], "<revision from start_command>");
    assert_eq!(
        (&add["task_id"], &add["action"]),
        (&json!(TASK), &json!("add"))
    );
    assert!(add.get("command_id").is_none());
    let text = membership["text"].as_str().unwrap();
    assert!(text.contains("triage_orchestrate action=start"), "{text}");
    assert_eq!(membership["notice"], text);
    assert_eq!(reply["_checklist"]["notices"], json!([text]));
    let recipient = "ID-1 is in no Triage; ask the conversation that sent you this work to add it.";
    assert_eq!(membership["recipient_text"], recipient);
    assert!(
        reply["host_request"]["prompt"]
            .as_str()
            .unwrap()
            .ends_with(recipient)
    );
    let step = reply["fallback"]["owner_step"].as_str().unwrap();
    assert!(step.contains("native broker reports"), "{step}");
    assert_mac_draft_steps(step);
}

#[checklist_test_pg::pg_test]
async fn codex_fallback_names_the_mac_draft_buttons() {
    let case = Case::with_reporter("codex_desktop", false).await;
    let reply = start(&case).await;
    assert_eq!(reply["state"], "unavailable", "{reply}");
    let step = reply["fallback"]["owner_step"].as_str().unwrap();
    assert!(step.starts_with("Codex did not start."), "{step}");
    assert_mac_draft_steps(step);
    let instruction = reply["fallback"]["instruction"].as_str().unwrap();
    assert!(
        instruction.contains("omit command_id on a fresh MCP write"),
        "{instruction}"
    );
    assert!(instruction.contains("command_status"), "{instruction}");
    assert!(
        instruction.contains("project_workspace_bind"),
        "{instruction}"
    );
    assert!(instruction.contains("work_claim"), "{instruction}");
}

#[checklist_test_pg::pg_test]
async fn codex_preparation_gives_a_caller_with_another_triage_its_own_guidance() {
    let case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    sqlx::query(
        "WITH plan AS (INSERT INTO checklist.triages(project_id,id,key,revision,name)
            VALUES($1,'plan-triage','P-T1',1,'Later'))
         UPDATE checklist.triage_memberships SET triage_id='plan-triage' WHERE project_id=$1",
    )
    .bind(PROJECT)
    .execute(&case.db.pool)
    .await
    .unwrap();
    let reply = start(&case).await;
    let membership = &reply["triage_membership"];
    assert_eq!(
        membership["text"],
        "ID-1 is in Triage P-T1 \"Later\", not in your Triage H-T1 \"Review batch\".",
        "{reply}"
    );
    assert_eq!(membership["caller_triage"]["triage_id"], "handoff-triage");
    assert_eq!(
        membership["add_command"]["arguments"]["group_id"],
        "handoff-triage"
    );
    assert!(membership.get("start_command").is_none());
    assert!(reply.get("_checklist").is_none());
    let recipient = membership["recipient_text"].as_str().unwrap();
    assert!(
        recipient.starts_with("ID-1 is in Triage P-T1 \"Later\", a plan"),
        "{recipient}"
    );
}

#[checklist_test_pg::pg_test]
async fn codex_preparation_tells_a_reenrolled_orchestrator_to_resume_not_start() {
    let mut case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    sqlx::query("DELETE FROM checklist.triage_memberships WHERE project_id=$1")
        .bind(PROJECT)
        .execute(&case.db.pool)
        .await
        .unwrap();
    reenroll(&mut case).await;
    let reply = start(&case).await;
    let membership = &reply["triage_membership"];
    let text = format!("ID-1 is in no Triage. {RECOVERY}");
    assert_eq!(membership["text"], text, "{reply}");
    assert!(!text.contains("action=start"), "{text}");
    assert_eq!(
        membership["caller_triage"]["orchestration_connection"],
        "recovery_required"
    );
    assert_resume_command(membership);
    assert!(membership.get("start_command").is_none(), "{membership}");
    let add = &membership["add_command"]["arguments"];
    assert_eq!(add["group_id"], "handoff-triage");
    assert_eq!(add["expected_revision"], "<revision from resume_command>");
    assert_eq!(membership["notice"], text.as_str());
    assert_eq!(reply["_checklist"]["notices"], json!([text]));
}

#[checklist_test_pg::pg_test]
async fn codex_preparation_names_resume_for_a_member_of_the_recovering_triage() {
    let mut case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    reenroll(&mut case).await;
    let reply = start(&case).await;
    let membership = &reply["triage_membership"];
    let text = format!("ID-1 is in your Triage H-T1 \"Review batch\". {RECOVERY}");
    assert_eq!(membership["text"], text, "{reply}");
    assert_resume_command(membership);
    assert!(membership.get("add_command").is_none(), "{membership}");
    assert!(membership.get("start_command").is_none(), "{membership}");
}

#[checklist_test_pg::pg_test]
async fn codex_preparation_keeps_the_current_orchestrator_text() {
    let case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    let reply = start(&case).await;
    let membership = &reply["triage_membership"];
    assert_eq!(
        membership["text"], "ID-1 is in your Triage H-T1 \"Review batch\".",
        "{reply}"
    );
    assert_eq!(
        membership["caller_triage"]["orchestration_connection"],
        "current"
    );
    for field in ["resume_command", "start_command", "add_command", "notice"] {
        assert!(membership.get(field).is_none(), "{field}: {membership}");
    }
    assert!(reply.get("_checklist").is_none());
}

const RECOVERY: &str = "Your Triage H-T1 \"Review batch\" needs recovery after re-enrollment: call \
    triage_orchestrate action=resume with resume_command before you dispatch. Do not start a second Triage.";

/// A new process of the same conversation: its orchestration keeps the earlier binding.
async fn reenroll(case: &mut Case) {
    sqlx::query("UPDATE checklist.triage_orchestrations SET details=jsonb_build_object('binding_generation',authorization_generation) WHERE project_id=$1")
        .bind(PROJECT).execute(&case.db.pool).await.unwrap();
    case.starter = case.db.agent(&case.key, &case.machine, &case.binding).await;
}

fn assert_resume_command(membership: &Value) {
    let resume = &membership["resume_command"];
    assert_eq!(resume["method"], "triage_orchestrate", "{membership}");
    let arguments = &resume["arguments"];
    assert_eq!(
        (&arguments["action"], &arguments["triage_id"]),
        (&json!("resume"), &json!("handoff-triage"))
    );
    assert_eq!(arguments["project_id"], PROJECT);
    let current = &membership["caller_triage"]["expected_revision"];
    assert!(current.is_i64() && &arguments["expected_revision"] == current);
    assert!(arguments["reason"].is_string() && arguments.get("command_id").is_none());
}

async fn start(case: &Case) -> Value {
    let args = json!({"task_id":TASK,"expected_revision":1});
    success(case.worker(&case.starter, START, args).await.unwrap())
}

fn assert_mac_draft_steps(step: &str) {
    for label in [
        "Codex continuation",
        "Prepare Codex draft",
        "Open Codex draft",
        "Send in Codex",
        "an unsent composer draft is not a running session",
    ] {
        assert!(step.contains(label), "{step}");
    }
    assert!(!step.contains("Use in Codex"), "{step}");
}

/// A recorded closure of generation 1 with one released claim and one fenced note.
async fn seed_closure(case: &Case, session: &str) {
    sqlx::query(
        "WITH closure AS (
            UPDATE checklist.sessions SET details=details || jsonb_build_object(
              'native_closure_ref',$3::text,'native_closure_old_generation',1) WHERE id=$2
         ), observation AS (
            INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,state,actor,created_at,details)
            VALUES($3,$1,'native_closure',1,$2,'released','checklist-native-lifecycle',statement_timestamp(),
              jsonb_build_object('observation_ref',$3::text,'old_authorization_generation',1))
         ), claim AS (
            INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,phase,state,authorization_generation,started_at,ended_at,details)
            VALUES($1,'closed-attempt',2,$4,$2,'implementation','released',1,statement_timestamp(),statement_timestamp(),
              jsonb_build_object('native_closure_ref',$3::text,'reason','Verified native closure.'))
         ), note AS (
            INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
            VALUES($1,'closed-note',1,$4,'checklist','system','system','note','all','Pick this up after the restart.',statement_timestamp())
         )
         INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,external_outcome,details)
         VALUES($1,'closed-delivery',2,'closed-note',$2,1,'fenced',statement_timestamp(),'never_dispatched',
           jsonb_build_object('fence_reason','native_closure'))",
    )
    .bind(PROJECT).bind(session).bind(CLOSURE).bind(TASK).execute(&case.db.pool).await.unwrap();
}
