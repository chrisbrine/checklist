//! CL-1006 rework regression tests (live PG 19):
//! 1. Trailing invalid/forged `evidence_refs` after a reviewer-authored ref are rejected.
//! 2. Optional `review_assessment` on non-playtest `reject` still validates `evidence_refs`.
//! 3. `task_bulk_edit` and `task_bulk_undo` naming one ticket by key and UUID abort with `INVALID_INPUT`.

use super::ac_checks::seed_targets;
use super::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use super::sql_inventory::{Cl1006Hooks, seed_project, seed_statuses};
use checklist_domain::identity::{Digest, KeyPurpose, Permission};
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_authority::prepare as prep_auth;
use checklist_store_identity::Credentials;
use checklist_store_project_service::projects::{self, Context, ReadError};
use checklist_store_projects::Actor;
use checklist_store_runtime::{authority, authority::Subject, review};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

struct ReviewEnv {
    fixture: Fixture,
    agents: Vec<Credentials>,
}

async fn seed_review_tables(pool: &sqlx::PgPool) {
    let mut db = pool.begin().await.unwrap();
    let q1 = "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)";
    let q2 = "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Epic')";
    let q3 = "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) \
        SELECT $1,s,1,s,s,p FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY t(s,p)";
    for sql in [q1, q2, q3] {
        sqlx::query(sql)
            .bind(PROJECT)
            .execute(&mut *db)
            .await
            .unwrap();
    }
    db.commit().await.unwrap();
}

const Q_OBJ: &str = "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,\
    revision,object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at) \
    VALUES($1,$1,$2,$3,'original',1,1,'fixture',$4,$5,$6,$7,'available',statement_timestamp(),statement_timestamp())";
const Q_ATT: &str = "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,\
    name,mode,availability,sha256,size,details) VALUES($1,$2,1,$3,$2,$4,'managed','available',\
    $5,$6,jsonb_build_object('author',$7::text,'origin','worker'))";
const Q_REF: &str = "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,\
    project_id,ticket_id,active) VALUES($1,'attachment',$2,'original',$3,$4,true)";
const Q_UP: &str = "INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,\
    expires_at,state,revision,issuer_id,issuer_generation,authority_epoch,incarnation,capability) \
    SELECT $1,$2,$3,1,$4,statement_timestamp(),'published',1,$3,$5,i.authority_epoch,i.incarnation,'review_evidence_add' \
    FROM checklist.installation i WHERE i.singleton";

async fn insert_report_rows(
    db: &mut PgConnection,
    (oid, uid, task, aid): (Uuid, Uuid, &str, &str),
    iss: &Credentials,
    report: &review::Report<'_>,
) {
    let sz = i64::try_from(report.bytes.len()).unwrap();
    let auth_gen: i64 = iss.issuer_generation.parse().unwrap();
    let d = report.digest.as_bytes();
    let q1 = binds!(
        sqlx::query(Q_OBJ),
        oid,
        PROJECT,
        task,
        aid,
        report.title,
        sz,
        d
    );
    q1.execute(&mut *db).await.unwrap();
    let q2 = binds!(
        sqlx::query(Q_ATT),
        PROJECT,
        aid,
        task,
        report.title,
        d,
        sz,
        &iss.issuer_id
    );
    q2.execute(&mut *db).await.unwrap();
    binds!(sqlx::query(Q_REF), oid, aid, PROJECT, task)
        .execute(&mut *db)
        .await
        .unwrap();
    let staged = format!("staged/{aid}");
    let q4 = binds!(
        sqlx::query(Q_UP),
        uid,
        oid,
        &iss.issuer_id,
        staged,
        auth_gen
    );
    q4.execute(&mut *db).await.unwrap();
}

impl ReviewEnv {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        let key = Key::new();
        let methods: Vec<String> = checklist_api::review::WORKER_COMMANDS
            .iter()
            .chain(checklist_api::review::REVIEWER_COMMANDS)
            .chain(&["work_claim", "work_release", "review_evidence_add"])
            .map(|m| (*m).to_owned())
            .collect();
        let mut app = machine_approval(Permission::Write);
        app.providers.insert("codex".into());
        app.workspaces[0].capabilities.extend(methods.clone());
        let target = key.target("cl1006-rev", KeyPurpose::MachineAttestation);
        let machine = fixture.enroll_machine_target(&key, target, app).await;
        let mut agents = Vec::with_capacity(2);
        for n in 0..2 {
            let mut b = native_binding();
            b.provider = "codex".into();
            b.conversation = format!("cl1006-rev-conv-{n}");
            b.native_installation = format!("cl1006-rev-inst-{n}");
            b.roles.insert("reviewer".into());
            b.capabilities.extend(methods.clone());
            agents.push(fixture.agent(&key, &machine, &b).await);
        }
        seed_review_tables(&fixture.pool).await;
        fixture.store.prepare_event_window().await.unwrap();
        Self { fixture, agents }
    }

    fn subject(&self, who: usize) -> Subject<'_> {
        let c = &self.agents[who];
        Subject::Agent {
            session: &c.issuer_id,
            principal: &c.issuer_id,
            generation: c.issuer_generation.parse().unwrap(),
        }
    }

    async fn run_claim(
        &self,
        db: &mut PgConnection,
        who: usize,
        args: &Value,
    ) -> Result<TransactionWork<Value>, ReadError> {
        let subj = self.subject(who);
        let p = prep_auth(db, "work_claim", PROJECT, args, None).await?;
        if args["phase"] == "review" {
            review::validate_claim_target(db, PROJECT, args, &subj).await?;
        }
        let mut out = authority::apply(db, &p, "work_claim", args, self.subject(who), None).await?;
        if args["phase"] == "review" {
            let aid = out.outcome["id"].as_str().unwrap();
            out.outcome["review_requirement_snapshot"] =
                review::pin_review_requirements(db, PROJECT, aid, &subj).await?;
        }
        Ok(out)
    }

    async fn run_cmd(&self, who: usize, method: &str, args: &Value) -> Result<Value, ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let res = if method == "work_claim" {
            self.run_claim(&mut db, who, args).await
        } else {
            let p = review::prepare(&mut db, PROJECT, method, args).await?;
            let subj = self.subject(who);
            review::apply_with_store(&mut db, &p, method, args, subj, &self.fixture.store).await
        };
        match res {
            Ok(w) => {
                db.commit().await.unwrap();
                Ok(w.outcome)
            }
            Err(e) => {
                db.rollback().await.unwrap();
                Err(e)
            }
        }
    }

    async fn attach_report(&self, claim: &Value, who: usize) -> Value {
        let args = json!({"attempt_id": claim["id"], "claim_token": claim["claim_token"],
            "title": "Rework review report", "body": "Inspected target decision."});
        let report = review::report_input(&args).unwrap();
        let (oid, uid) = (Uuid::new_v4(), Uuid::new_v4());
        let (aid, task) = (oid.to_string(), claim["task_id"].as_str().unwrap());
        let mut db = self.fixture.pool.begin().await.unwrap();
        insert_report_rows(&mut db, (oid, uid, task, &aid), &self.agents[who], &report).await;
        let p = review::prepare(&mut db, PROJECT, "review_evidence_add", &args)
            .await
            .unwrap();
        let out = review::attach_uploaded_report(&mut db, &p, &args, self.subject(who), uid)
            .await
            .unwrap();
        db.commit().await.unwrap();
        json!({"artifact_id": out.outcome["id"], "sha256": out.outcome["sha256"]})
    }

    async fn setup_claim(&self, title: &str) -> (Value, Value, Value) {
        let tid = Uuid::new_v4().to_string();
        let q_tk = "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,\
            title,readiness,kind,details) VALUES($1,$2,$2,1,'epic','queued',$3,'ready','question',\
            '{\"acceptance_revision\":1,\"acceptance\":[]}')";
        binds!(sqlx::query(q_tk), PROJECT, &tid, title)
            .execute(&self.fixture.pool)
            .await
            .unwrap();
        let imp = self
            .run_cmd(
                0,
                "work_claim",
                &json!({"task_id":tid,"expected_revision":1}),
            )
            .await
            .unwrap();
        let sub_a = json!({"attempt_id":imp["id"],"claim_token":imp["claim_token"],"acceptance_revision":1,
            "evidence_manifest":{"kind":"decision","decision":{"text":"Exact decision"}}});
        let sub = self.run_cmd(0, "work_submit", &sub_a).await.unwrap();
        let q_rr = "SELECT r.id::text,t.revision::bigint FROM checklist.review_requests r \
            JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id \
            WHERE r.project_id=$1 AND r.task_id=$2 AND r.manifest_id=$3 AND r.gate='review' AND r.state='queued' LIMIT 1";
        let (rrid, rev): (String, i64) = binds!(
            sqlx::query_as(q_rr),
            PROJECT,
            &tid,
            sub["manifest_id"].as_str()
        )
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        let c_a = json!({"task_id":tid,"expected_revision":rev,"phase":"review",
            "review_request_id":rrid,"target_manifest_id":sub["manifest_id"],"gate":"review"});
        let claim = self.run_cmd(1, "work_claim", &c_a).await.unwrap();
        let mut conn = self.fixture.pool.acquire().await.unwrap();
        let ctx_q =
            json!({"task_id":tid,"target_manifest_id":claim["manifest_id"],"gate":"review"});
        let rrid_s = claim["review_request_id"].as_str().unwrap();
        let ctx = review::context(&mut conn, PROJECT, rrid_s, &ctx_q, &self.subject(1))
            .await
            .unwrap();
        drop(conn);
        let report_ref = self.attach_report(&claim, 1).await;
        (claim, ctx["review_contract"].clone(), report_ref)
    }
}

fn verdict_with_assessment(
    claim: &Value,
    contract: &Value,
    label: &str,
    refs: Value,
    row_ref: &Value,
) -> Value {
    let rows = |k: &str| -> Vec<Value> {
        contract[k].as_array().unwrap().iter()
            .map(|r| json!({"requirement_id":r["id"],"result":"pass","rationale":"Observed.","evidence_refs":[row_ref]}))
            .collect()
    };
    json!({
        "attempt_id": claim["id"], "claim_token": claim["claim_token"],
        "review_request_id": claim["review_request_id"], "target_manifest_id": claim["manifest_id"],
        "gate": claim["gate"], "verdict": label, "checks": [],
        "review_assessment": {
            "contract_sha256": contract["sha256"], "target_manifest_id": claim["manifest_id"],
            "acceptance": rows("acceptance"), "project_requirements": rows("project_requirements"),
            "evidence_refs": refs, "instruction_coverage": contract["project_instruction_refs"],
            "all_applicable_project_requirements_assessed": true, "additional_requirements": []
        }
    })
}

fn rule_code(res: Result<Value, ReadError>) -> &'static str {
    match res {
        Err(ReadError::Rule(code, _)) => code,
        other => panic!("expected ReadError::Rule, got {other:?}"),
    }
}

async fn assert_verdict_cases(
    env: &ReviewEnv,
    (claim, contract, good): (&Value, &Value, &Value),
    verdict: &str,
    bad_cases: &[(Value, &str)],
) {
    for (refs, want) in bad_cases {
        let args = verdict_with_assessment(claim, contract, verdict, refs.clone(), good);
        assert_eq!(
            rule_code(env.run_cmd(1, "review_record", &args).await),
            *want
        );
    }
    let ok = verdict_with_assessment(claim, contract, verdict, json!([good.clone()]), good);
    env.run_cmd(1, "review_record", &ok).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn cl1006_rework_selected_refs_rejects_trailing_invalid_ref() {
    let env = ReviewEnv::new().await;
    let (claim, contract, good) = env.setup_claim("Trailing ref check").await;
    let forged = json!({"artifact_id": "forged-missing", "sha256": Digest::hash(b"forged")});
    let malformed = json!({"artifact_id": "", "sha256": Digest::hash(b"bad")});
    let cases = [
        (json!([good.clone(), forged]), "EVIDENCE_STALE"),
        (json!([good.clone(), malformed]), "INVALID_INPUT"),
        (json!([good.clone(), "not-an-object"]), "INVALID_INPUT"),
    ];
    assert_verdict_cases(&env, (&claim, &contract, &good), "pass", &cases).await;
}

#[checklist_test_pg::pg_test]
async fn cl1006_rework_optional_reject_assessment_validates_evidence_refs() {
    let env = ReviewEnv::new().await;
    let (claim, contract, good) = env.setup_claim("Optional reject assessment").await;
    let forged = json!({"artifact_id": "forged-reject", "sha256": Digest::hash(b"forged")});
    let malformed = json!({"artifact_id": "", "sha256": Digest::hash(b"bad")});
    let cases = [
        (json!([forged]), "EVIDENCE_STALE"),
        (json!([malformed]), "INVALID_INPUT"),
    ];
    assert_verdict_cases(&env, (&claim, &contract, &good), "reject", &cases).await;
}

async fn run_bulk(conn: &mut PgConnection, method: &str, args: &Value, cid: &str) -> Terminal {
    let actor = Actor {
        principal: "owner".into(),
        issuer: "owner-1".into(),
        generation: 1,
        key_version: 1,
        proof: None,
        command_id: cid.into(),
    };
    let hooks = Cl1006Hooks;
    let ctx = Context {
        actor: &actor,
        origin: None,
        hooks: &hooks,
    };
    projects::execute(conn, method, Some(PROJECT), args, ctx)
        .await
        .unwrap()
        .outcome
}

fn unwrap_bulk_ok(term: Terminal, label: &str) -> Value {
    match term {
        Terminal::Success(ReceiptBody::Inline(v)) => v,
        other => panic!("{label}: expected inline success, got {other:?}"),
    }
}

async fn assert_dup_bulk_aborts(conn: &mut PgConnection, method: &str, base: Value) {
    for preview in [true, false] {
        let mut args = base.clone();
        args["preview"] = json!(preview);
        let out = run_bulk(conn, method, &args, &Uuid::new_v4().to_string()).await;
        assert!(
            matches!(&out, Terminal::Failure { code, .. } if code == "INVALID_INPUT"),
            "{method} preview={preview}: expected top-level INVALID_INPUT, got {out:?}"
        );
    }
}

async fn record_bulk_receipt(conn: &mut PgConnection, cid: &str, receipt: &Value) {
    let q = "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,\
        incarnation,admitted_at,terminal_at,state,semantic_committed,result,replay_until) \
        SELECT 'owner',$1,$2,'task_bulk_edit',$3,i.incarnation,statement_timestamp(),\
        statement_timestamp(),'succeeded',true,$4,statement_timestamp()+interval '1 hour' \
        FROM checklist.installation i WHERE i.singleton";
    binds!(sqlx::query(q), cid, PROJECT, [0u8; 32].as_slice(), receipt)
        .execute(&mut *conn)
        .await
        .unwrap();
}

#[checklist_test_pg::pg_test]
async fn cl1006_rework_bulk_duplicate_canonical_task_aborts_invalid_input() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_project(&f.pool, PROJECT, "ID").await;
    let (todo, _, epic) = seed_statuses(&f.pool, PROJECT).await;
    let ids = seed_targets(&f.pool, &todo, &epic).await;
    let mut conn = f.pool.acquire().await.unwrap();
    let q_brief = "UPDATE checklist.tickets SET details=jsonb_build_object('brief','Bulk target') \
                   WHERE project_id=$1 AND id=$2";
    binds!(sqlx::query(q_brief), PROJECT, &ids[0])
        .execute(&mut *conn)
        .await
        .unwrap();
    let dup1 = json!([{"task_id":"ID-100","expected_revision":1},{"task_id":ids[0],"expected_revision":1}]);
    let edit_base = json!({"tasks":dup1,"changes":{"kind":"readiness","to":"draft"}});
    assert_dup_bulk_aborts(&mut conn, "task_bulk_edit", edit_base).await;

    let orig_cid = Uuid::new_v4().to_string();
    let apply = json!({"tasks":[{"task_id":ids[0],"expected_revision":1}],"preview":false,
        "changes":{"kind":"readiness","to":"draft"}});
    let receipt = unwrap_bulk_ok(
        run_bulk(&mut conn, "task_bulk_edit", &apply, &orig_cid).await,
        "edit",
    );
    assert_eq!(receipt["affected_count"], 1);
    record_bulk_receipt(&mut conn, &orig_cid, &receipt).await;

    let dup2 = json!([{"task_id":"ID-100","expected_revision":2},{"task_id":ids[0],"expected_revision":2}]);
    assert_dup_bulk_aborts(
        &mut conn,
        "task_bulk_undo",
        json!({"original_command_id":orig_cid,"tasks":dup2}),
    )
    .await;

    let ok_undo = json!({"original_command_id":orig_cid,
        "tasks":[{"task_id":"ID-100","expected_revision":2}],"preview":false});
    let undone = unwrap_bulk_ok(
        run_bulk(
            &mut conn,
            "task_bulk_undo",
            &ok_undo,
            &Uuid::new_v4().to_string(),
        )
        .await,
        "undo",
    );
    assert_eq!(undone["affected_count"], 1);
}
