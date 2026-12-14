use super::*;

const KEY_CAPABILITIES: &[&str] = &[
    "task_get",
    "policy_get",
    "attachment_list",
    "history_list",
    "media_round_list",
    "cleanup_job_list",
    "attachment_cleanup_preview",
    "task_archive",
    "codex_thread_start",
    "session_attach_task",
    "task_bulk_edit",
    "task_bulk_undo",
    "work_health_respond",
    "import_preview",
    "import_commit",
];

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture.agent(WORKER, "worker", KEY_CAPABILITIES).await;
    seed_tickets(&fixture).await;

    let by_key = fixture
        .call(
            &token,
            "task_get",
            json!({"project_id": PROJECT, "key": "CORE-1"}),
            JSON,
            "",
        )
        .await;
    assert_eq!(by_key["id"], "ticket-one", "{by_key}");

    assert_task_get(&fixture, &token, "UNKNOWN-99", "NOT_FOUND").await;
    assert_task_get(&fixture, &token, "", "INVALID_INPUT").await;
    assert_task_get(&fixture, &token, "bad\nkey", "INVALID_INPUT").await;
    assert_prevalidation_reads(&fixture, &token).await;
    assert_prevalidation_writes(&fixture, &token).await;
    assert_bulk_and_health_writes(&fixture, &token).await;
    assert_import_epic_refusals(&fixture, &token).await;
    assert_duplicate_key_conflict(&fixture, &token).await;
}

async fn assert_duplicate_key_conflict(fixture: &Fixture, token: &str) {
    sqlx::query("ALTER TABLE checklist.tickets DROP CONSTRAINT tickets_project_id_key_key")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET key='DUP-1' WHERE project_id=$1 AND id IN ('ticket-one','ticket-two')",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_task_get(fixture, token, "DUP-1", "CONFLICT").await;
}

async fn seed_tickets(fixture: &Fixture) {
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'kl-queued',1,'Queued','queued',0)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'kl-epic','CORE-E1',1,'Key lookup epic')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
         VALUES($1,'ticket-one','CORE-1',1,'kl-epic','kl-queued','One','work','ready'),
               ($1,'ticket-two','CORE-2',1,'kl-epic','kl-queued','Two','work','ready')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
}

async fn assert_task_get(fixture: &Fixture, token: &str, raw: &str, code: &str) {
    for field in ["task_id", "key"] {
        let mut args = json!({"project_id": PROJECT});
        args[field] = json!(raw);
        let reply = fixture.call(token, "task_get", args, JSON, "").await;
        assert_field_error(&reply, "task_get", code, field);
    }
}

async fn assert_prevalidation_reads(fixture: &Fixture, token: &str) {
    for (tool, field) in [
        ("policy_get", "task_id"),
        ("attachment_list", "task_id"),
        ("history_list", "task_id"),
        ("history_list", "epic_id"),
        ("history_list", "triage_id"),
        ("media_round_list", "task_id"),
        ("cleanup_job_list", "task_id"),
    ] {
        for bad in ["", "bad\nkey"] {
            let mut args = json!({"project_id": PROJECT});
            args[field] = json!(bad);
            let reply = fixture.call(token, tool, args, JSON, "").await;
            assert_field_error(&reply, tool, "INVALID_INPUT", field);
        }
    }
}

async fn assert_prevalidation_writes(fixture: &Fixture, token: &str) {
    let cases = [
        (
            "codex_thread_start",
            json!({"project_id": PROJECT, "task_id": "bad\nkey"}),
        ),
        (
            "session_attach_task",
            json!({"project_id": PROJECT, "task_id": "bad\nkey"}),
        ),
        (
            "attachment_cleanup_preview",
            json!({"project_id": PROJECT, "task_id": "bad\nkey"}),
        ),
        (
            "task_archive",
            json!({"project_id": PROJECT, "task_id": "bad\nkey", "cleanup": true, "expected_revision": 1}),
        ),
    ];
    for (tool, args) in cases {
        let (reply, _) = fixture.admitted_call(token, tool, args, (JSON, "")).await;
        assert_field_error(&reply, tool, "INVALID_INPUT", "task_id");
    }
}

async fn assert_bulk_and_health_writes(fixture: &Fixture, token: &str) {
    let cases = [
        (
            "task_bulk_edit",
            json!({"project_id": PROJECT, "tasks": [{"task_id": "bad\nkey", "expected_revision": 1}],
                "changes": {"kind": "status", "action": "queue"}}),
            "task_id",
        ),
        (
            "task_bulk_edit",
            json!({"project_id": PROJECT, "tasks": [{"task_id": "ticket-one", "expected_revision": 1}],
                "changes": {"kind": "triage", "triage_id": "bad\nkey", "action": "add"}}),
            "triage_id",
        ),
        (
            "task_bulk_undo",
            json!({"project_id": PROJECT, "tasks": [{"task_id": "bad\nkey", "expected_revision": 1}],
                "original_command_id": Uuid::new_v4().to_string()}),
            "task_id",
        ),
        (
            "work_health_respond",
            json!({"project_id": PROJECT, "task_id": "bad\nkey", "request_id": "req-1",
                "expected_revision": 1, "progress": "checking"}),
            "task_id",
        ),
    ];
    for (tool, args, field) in cases {
        let (reply, _) = fixture.admitted_call(token, tool, args, (JSON, "")).await;
        assert_field_error(&reply, tool, "INVALID_INPUT", field);
    }
}

async fn assert_import_epic_refusals(fixture: &Fixture, token: &str) {
    let digest = "0".repeat(64);
    for bad in ["", "bad\nkey"] {
        let preview = json!({
            "project_id": PROJECT, "staged_upload": "upload-1",
            "source_format": "checklist-project/1", "source_namespace": "ns",
            "epic_id": bad,
        });
        let (reply, _) = fixture
            .admitted_call(token, "import_preview", preview, (JSON, ""))
            .await;
        assert_field_error(&reply, "import_preview", "INVALID_INPUT", "epic_id");
        let commit = json!({
            "project_id": PROJECT, "staged_upload": "upload-1",
            "source_format": "checklist-project/1", "source_namespace": "ns",
            "expected_revision": 1, "preview_digest": digest, "epic_id": bad,
        });
        let (reply, _) = fixture
            .admitted_call(token, "import_commit", commit, (JSON, ""))
            .await;
        assert_field_error(&reply, "import_commit", "INVALID_INPUT", "epic_id");
    }
}

fn assert_field_error(reply: &Value, tool: &str, code: &str, field: &str) {
    assert_eq!(reply["error"]["code"], code, "{tool}: {reply}");
    assert_eq!(
        reply["error"]["details"],
        json!({"field": field}),
        "{tool}: {reply}"
    );
}
