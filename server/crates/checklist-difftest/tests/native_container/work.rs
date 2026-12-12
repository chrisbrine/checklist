use super::{Case, Credentials, source};
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn seed_ticket(case: &Case, project: &str, ticket: &str, status: &str) {
    let pool = &case.fixture.pool;
    sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'fixture-epic','ID-E1',1,'Fixture') ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','done']) WITH ORDINALITY s(name,position)
         ON CONFLICT DO NOTHING"
    ).bind(project).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
         VALUES($1,$2,$2,1,'fixture-epic',$3,$2,'ready','question','{\"acceptance_revision\":1}')"
    ).bind(project).bind(ticket).bind(status).execute(pool).await.unwrap();
}

pub(super) struct Claims {
    project: String,
    root: Value,
    child: Value,
}

pub(super) async fn claim_project(case: &Case, project: &str) -> Claims {
    let root = claim(case, project, &case.root, "root-work").await;
    let child = claim(case, project, &case.child, "child-work").await;
    source::assert_capture_refused(case, &case.root, project, &root).await;
    source::assert_capture_refused(case, &case.child, project, &child).await;
    Claims {
        project: project.into(),
        root,
        child,
    }
}

pub(super) async fn claim(case: &Case, project: &str, agent: &Credentials, task: &str) -> Value {
    seed_ticket(case, project, task, "queued").await;
    let path = format!("/v1/queries/task_context?project_id={project}&task_id={task}");
    let (status, reply) = case.http.get(agent, &path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {reply}");
    assert_eq!(reply["data"]["task"]["id"], task, "{reply}");
    let triage = case
        .http
        .call(
            &case.fixture,
            agent,
            "triage_orchestrate",
            json!({"project_id":project,"action":"start","name":task}),
        )
        .await;
    assert_eq!(triage["name"], task, "{triage}");
    assert_eq!(
        triage["orchestrator"]["session_id"], agent.issuer_id,
        "{triage}"
    );
    let claim = case
        .http
        .call(
            &case.fixture,
            agent,
            "work_claim",
            json!({"project_id":project,"task_id":task,"expected_revision":1}),
        )
        .await;
    assert_eq!(claim["task"]["status_category"], "active", "{claim}");
    claim
}

impl Claims {
    pub(super) async fn submit_and_review(&self, case: &Case, reviewer: &Credentials) {
        for (agent, other, claim) in [
            (&case.root, &case.child, &self.root),
            (&case.child, &case.root, &self.child),
        ] {
            assert_carried(case, agent, &self.project, claim).await;
            let submitted = submit(case, agent, &self.project, claim).await;
            review(case, &self.project, &submitted, other, reviewer).await;
        }
    }
}

async fn assert_carried(case: &Case, agent: &Credentials, project: &str, claim: &Value) {
    let generation: i64 = sqlx::query_scalar(
        "SELECT authorization_generation::bigint FROM checklist.attempts
         WHERE project_id=$1 AND id=$2 AND session_id=$3 AND state='active'",
    )
    .bind(project)
    .bind(claim["id"].as_str().unwrap())
    .bind(&agent.issuer_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(generation.to_string(), agent.issuer_generation, "{project}");
}

async fn submit(case: &Case, agent: &Credentials, project: &str, claim: &Value) -> Value {
    let submitted = case.http.call(&case.fixture, agent, "work_submit", json!({
        "project_id":project,"task_id":claim["task"]["id"],"expected_revision":claim["task"]["revision"],
        "attempt_id":claim["id"],"claim_token":claim["claim_token"],"acceptance_revision":1,
        "evidence_manifest":{"kind":"decision","decision":{"text":"Synthetic exact decision"}}
    })).await;
    assert_eq!(
        submitted["task"]["status_category"], "review",
        "{submitted}"
    );
    submitted
}

async fn review(
    case: &Case,
    project: &str,
    submitted: &Value,
    same_conversation: &Credentials,
    reviewer: &Credentials,
) {
    let mut selector = json!({
        "project_id":project,"task_id":submitted["task"]["id"],"review_request_id":submitted["review_request_ids"][0],
        "target_manifest_id":submitted["manifest_id"],"gate":"review","provider":case.binding.provider
    });
    let prepared = case.http.review_prepare(reviewer, &selector).await;
    assert_eq!(
        prepared["review_request"]["id"], selector["review_request_id"],
        "{prepared}"
    );
    selector.as_object_mut().unwrap().remove("provider");
    selector["phase"] = json!("review");
    selector["expected_revision"] = submitted["task"]["revision"].to_owned();
    let (_, refused) = case
        .http
        .command(&case.fixture, same_conversation, "work_claim", &selector)
        .await;
    assert_eq!(refused["error"]["code"], "REVIEW_INDEPENDENCE", "{refused}");
    let claim = case
        .http
        .call(&case.fixture, reviewer, "work_claim", selector)
        .await;
    let result = case
        .http
        .call(
            &case.fixture,
            reviewer,
            "review_record",
            json!({
                "project_id":project,"task_id":claim["task_id"],"attempt_id":claim["id"],
                "claim_token":claim["claim_token"],"review_request_id":claim["review_request_id"],
                "target_manifest_id":claim["manifest_id"],"gate":claim["gate"],
                "verdict":"reject","checks":[]
            }),
        )
        .await;
    assert_eq!(result["verdict"], "reject", "{result}");
}
