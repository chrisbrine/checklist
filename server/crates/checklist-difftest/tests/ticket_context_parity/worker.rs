use super::*;
use checklist_domain::identity::{KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use identity_fixture::{Key, machine_approval, native_binding};

struct WorkerContext {
    fixture: Fixture,
    client: Client,
    url: Url,
    server: tokio::task::JoinHandle<()>,
    worker: Credentials,
    other: Credentials,
}

impl Drop for WorkerContext {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl WorkerContext {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed(&fixture).await;
        sqlx::raw_sql(include_str!("worker.sql"))
            .execute(&fixture.pool)
            .await
            .unwrap();
        let (worker, other) = enroll_workers(&fixture).await;
        sqlx::query(
            "UPDATE checklist.attempts SET state='active',session_id=$1,principal=$1,
                     authorization_generation=1,token_verifier=decode(repeat('aa',32),'hex')
                     WHERE project_id=$2 AND id='attempt-50'",
        )
        .bind(&worker.issuer_id)
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id='attempt-50' WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
        let (client, url, server) = serve(&fixture).await;
        Self {
            fixture,
            client,
            url,
            server,
            worker,
            other,
        }
    }

    async fn read(&self, worker: &Credentials, args: &[(&str, &str)]) -> (StatusCode, Value) {
        let mut url = self.url.join("v1/queries/task_context").unwrap();
        url.query_pairs_mut()
            .append_pair("project_id", PROJECT)
            .append_pair("task_id", TASK)
            .extend_pairs(args.iter().copied());
        let response = self
            .client
            .get(url)
            .bearer_auth(&worker.access_token)
            .send()
            .await
            .unwrap();
        (
            response.status(),
            serde_json::from_str(&response.text().await.unwrap()).unwrap(),
        )
    }

    async fn context(&self, args: &[(&str, &str)]) -> Value {
        let (status, value) = self.read(&self.worker, args).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["data"].clone()
    }
}

async fn enroll_workers(fixture: &Fixture) -> (Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = ["task_context".to_owned()].into();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("worker-context-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.capabilities = ["task_context".to_owned()].into();
    binding.conversation = "worker-context-main".into();
    let worker = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "worker-context-other".into();
    let other = fixture.agent(&key, &machine, &binding).await;
    (worker, other)
}

#[tokio::test]
async fn worker_context_returns_compact_summary_and_scoped_full_packet() {
    let case = WorkerContext::new().await;
    let summary = case.context(&[("detail_level", "summary")]).await;
    assert_summary(&case, &summary);
    let full = case.context(&[("detail_level", "full")]).await;
    assert_summary(&case, &full);
    let first = full["records"].as_array().unwrap();
    assert_eq!(first.len(), 50);
    assert_eq!(first[0]["record_type"], "message");
    assert_eq!(first[0]["body"].as_str().unwrap().len(), 1300);
    let cursor = full["next_history_cursor"].as_str().unwrap();
    let tail = case.context(&[("history_cursor", cursor)]).await;
    assert!(
        tail["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["record_type"] == "manifest")
    );
    assert!(!tail.to_string().contains("PRIVATE-FIXTURE"));
    let (status, _) = case
        .read(&case.worker, &[("inspection_manifest_id", "target")])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(summary.get("records").is_none());
    assert!(summary.get("next_history_cursor").is_none());
}

fn assert_summary(case: &WorkerContext, packet: &Value) {
    assert_eq!(packet["context_version"], 1);
    assert_eq!(packet["task"]["id"], TASK);
    assert_eq!(packet["project"]["brief"], "Current project brief");
    assert_eq!(
        packet["project"]["pinned_decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(packet["project"]["pinned_decisions"][0]["id"], "bug-pin");
    assert_eq!(packet["source_revisions"]["context_revision"], 3);
    assert_eq!(packet["handler"]["session_id"], case.worker.issuer_id);
    assert_eq!(packet["prior_handler"]["id"], "attempt-49");
    assert_eq!(packet["next_action"], "continue_implementation");
    assert_eq!(
        packet["review_requirements"]["required_gates"],
        json!(["review"])
    );
    assert_compact_history(packet);
}

fn assert_compact_history(packet: &Value) {
    assert_eq!(packet["counts"]["attempts"], 51);
    assert_eq!(packet["counts"]["messages"], 1);
    assert_eq!(packet["recent_messages"][0]["body_truncated"], true);
    assert_eq!(packet["truncated"], true);
    assert!(packet["direction_cursor"].is_string());
    assert!(packet.get("owner_note_destination").is_none());
    assert!(!packet.to_string().contains("PRIVATE-FIXTURE"));
}

#[tokio::test]
async fn worker_context_selects_only_retained_context_in_its_project() {
    let case = WorkerContext::new().await;
    let context = case
        .context(&[("context_revision_id", "prior-context")])
        .await;
    let previous = &context["historical_project_context"];
    assert_eq!(previous["id"], "prior-context");
    assert_eq!(previous["project_id"], PROJECT);
    assert_eq!(previous["brief"], "Retained project brief");
    assert_eq!(previous["pinned_decisions"][0]["id"], "earlier-pin");
    assert_eq!(context["project"]["brief"], "Current project brief");
    for id in ["foreign-context", "missing-context", "wrong-family"] {
        let (status, response) = case
            .read(&case.worker, &[("context_revision_id", id)])
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
        assert_eq!(response["error"]["code"], "NOT_FOUND");
    }
}

#[tokio::test]
async fn worker_context_cursor_pages_replays_and_fences_scope() {
    let case = WorkerContext::new().await;
    let full = case
        .context(&[
            ("detail_level", "full"),
            ("context_revision_id", "prior-context"),
        ])
        .await;
    assert_eq!(full["has_more_records"], true);
    let cursor = full["next_history_cursor"].as_str().unwrap();
    let args = [
        ("history_cursor", cursor),
        ("context_revision_id", "prior-context"),
    ];
    let more = case.context(&args).await;
    let repeated = case.context(&args).await;
    assert_eq!(more["records"], repeated["records"]);
    assert_eq!(more["has_more_records"], false);
    assert!(more["next_history_cursor"].is_null());
    let first = full["records"].as_array().unwrap();
    assert!(
        more["records"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| !first.contains(row))
    );
    assert_cursor_reset(case.read(&case.other, &args).await);
    assert_cursor_reset(case.read(&case.worker, &[("history_cursor", cursor)]).await);
    sqlx::query(
        "UPDATE checklist.attempts SET revision=revision+1 WHERE project_id=$1 AND id='attempt-49'",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    assert_cursor_reset(case.read(&case.worker, &args).await);
}

fn assert_cursor_reset((status, value): (StatusCode, Value)) {
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], "CURSOR_RESET");
}
