use super::{
    AUTHORING, Assembly, INTAKE, OTHER_PROJECT, PROJECT, adopt_type, create_round, create_type, id,
    json_response, owner_data, queued_failure, queued_ticket, scoped_owner_data, seed_project,
};
use crate::assembly::operation_wait::{ROUTE, error_code};
use checklist_domain::media_authoring::sha256;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn run() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let title = "Synthetic selected source";
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let mut intake: Value = serde_json::from_str(INTAKE).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gb-fence") {
        intake["trace"] = swift;
    }
    let input = intake["selected_text"].as_str().unwrap().as_bytes();
    let uploaded =
        super::super::upload::upload(&server, None, "selected.txt", "media", input).await;
    let draft = create_type(&server, &authoring).await;
    adopt_type(&server, &draft).await;
    let round = create_round(&server, id(&draft), title).await;
    let selected_receipt = preview_selected_bytes(&server, &round, &uploaded, &intake).await;
    park_worker_jobs(&server.db.pool).await;
    check_purge_controls(&server, &draft, &uploaded["object_id"], &intake).await;
    publish_retained_receipt(&server, &round, &intake, &selected_receipt).await;
}

async fn preview_selected_bytes(
    server: &Assembly,
    round: &Value,
    uploaded: &Value,
    intake: &Value,
) -> Value {
    let owner = &server.db.owner;
    let forbidden_path = server
        .owner_command(
            "media_intake_preview",
            Some(PROJECT),
            &json!({
                "round_id":id(round),"sources":[{"path":"/synthetic/local-only.txt"}],
            }),
        )
        .await;
    queued_failure(server, owner, forbidden_path, &json!("INVALID_INPUT")).await;
    let selected = server
        .owner_command(
            "media_intake_preview",
            Some(PROJECT),
            &json!({
                "round_id":id(round),"sources":[{"object_id":uploaded["object_id"]}],
            }),
        )
        .await;
    let (status, selected_receipt) = server.terminal(owner, Some(PROJECT), selected).await;
    assert_eq!(status, StatusCode::OK);
    let selected = &selected_receipt["data"];
    let rows = selected["rows"]
        .as_array()
        .expect("preview of real selected-file bytes");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["sha256"], intake["trace"]["selected_text_sha256"]);

    selected_receipt
}

async fn park_worker_jobs(pool: &sqlx::PgPool) {
    // Keep the second admission queued so the real purge can commit first.
    // The trigger changes only the claim time in this disposable fixture.
    sqlx::raw_sql(
        "CREATE FUNCTION public.fixture_park_intake() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.kind='operation' AND EXISTS (
                SELECT FROM checklist.operations WHERE id::text=NEW.target_id
                    AND method='media_intake_preview'
             ) THEN
                 NEW.available_at=clock_timestamp()+interval '1 hour';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER fixture_park_intake BEFORE INSERT ON checklist.worker_jobs
           FOR EACH ROW EXECUTE FUNCTION public.fixture_park_intake();",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'fixture-epic','ID-E1',1,'Synthetic foreign scope')",
    )
    .bind(OTHER_PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'queued',1,'queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn check_purge_controls(server: &Assembly, draft: &Value, object_id: &Value, intake: &Value) {
    let same = queued_ticket(server, "Unrelated purge control").await;
    let foreign = scoped_owner_data(
        server,
        OTHER_PROJECT,
        "task_create",
        &json!({
            "epic_id":"fixture-epic","title":"Foreign purge control",
        }),
    )
    .await;
    let literal_round = owner_data(
        server,
        "media_round_create",
        &json!({
            "type_id":id(draft),"title":"Literal intake control",
        }),
    )
    .await;
    // The previews of this round stay unconfirmed, so it is never published.
    let parked = create_round(server, id(draft), "Previews beside a purge").await;
    check_removed_source(server, &parked, intake).await;
    check_parked_receipts(
        server,
        &parked,
        object_id,
        intake,
        &literal_round,
        [same.as_str(), id(&foreign)],
    )
    .await;
}

async fn check_parked_receipts(
    server: &Assembly,
    round: &Value,
    object_id: &Value,
    intake: &Value,
    literal_round: &Value,
    tickets: [&str; 2],
) {
    let owner = &server.db.owner;
    let args = json!({"round_id":id(round),"sources":[{"object_id":object_id}]});
    for (project, ticket) in [(PROJECT, tickets[0]), (OTHER_PROJECT, tickets[1])] {
        let pending = park_intake(server, &args).await;
        let literal = if project == OTHER_PROJECT {
            Some(
                park_intake(
                    server,
                    &json!({"round_id":id(literal_round),"text":intake["text"]}),
                )
                .await,
            )
        } else {
            None
        };
        purge_control(server, project, ticket).await;
        // The Swift app expired a preview when any ticket was purged while it waited. Since CL-886
        // the purge of an unrelated ticket does not end it.
        let result = run_parked_intake(server, &pending).await;
        assert_eq!(
            result["data"]["rows"][0]["sha256"],
            intake["trace"]["selected_text_sha256"],
            "{ROUTE}: {}",
            error_code(&result)
        );
        let command = pending["command_id"].as_str().unwrap();
        let replay = server.get(&format!("/v1/commands/{command}"), owner);
        let (_, replay) = json_response(replay, StatusCode::OK).await;
        assert_eq!(replay["data"], result["data"]);
        if let Some(literal) = literal {
            let result = run_parked_intake(server, &literal).await;
            assert!(
                result["data"]["state"] == intake["trace"]["literal_foreign_project"],
                "{ROUTE}: {}",
                error_code(&result)
            );
        }
    }
}

/// A preview that waits while the ticket of its file is purged shows nothing of that file.
async fn check_removed_source(server: &Assembly, round: &Value, intake: &Value) {
    let text = "Bytes of a purged ticket";
    let doomed = queued_ticket(server, "Doomed source").await;
    let ticket = Some(doomed.as_str());
    let name = "doomed-source.txt";
    let upload = super::super::upload::upload(server, ticket, name, "media", text.as_bytes()).await;
    let args = json!({"round_id":id(round),"sources":[{"object_id":upload["object_id"]}]});
    let pending = park_intake(server, &args).await;
    purge_control(server, PROJECT, &doomed).await;
    let result = run_parked_intake(server, &pending).await;
    let row = &result["data"]["rows"][0];
    assert_eq!(
        row["error_code"],
        "MEDIA_SOURCE_UNAVAILABLE",
        "{ROUTE}: {}",
        error_code(&result)
    );
    let shown = result.to_string();
    for removed in [text, name, &sha256(text.as_bytes())] {
        assert!(!shown.contains(removed), "the preview shows {removed}");
    }
    assert_ne!(row["sha256"], intake["trace"]["selected_text_sha256"]);
}

async fn publish_retained_receipt(
    server: &Assembly,
    round: &Value,
    intake: &Value,
    selected_receipt: &Value,
) {
    let owner = &server.db.owner;
    let command = selected_receipt["command_id"].as_str().unwrap();
    let (_, retained) = json_response(
        server.get(&format!("/v1/commands/{command}"), owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        retained["data"]["rows"][0]["sha256"],
        intake["trace"]["selected_text_sha256"]
    );
    let retained = &retained["data"];
    let confirmed = owner_data(
        server,
        "media_intake_confirm",
        &json!({
            "intake_id":id(retained),"expected_revision":retained["revision"],
            "plan_id":retained["plan_id"],"plan_digest":retained["plan"]["digest"],
        }),
    )
    .await;
    let captured = owner_data(
        server,
        "media_intake_capture",
        &json!({
            "intake_id":id(&confirmed),"expected_revision":confirmed["revision"],
            "plan_id":confirmed["plan_id"],"row_ids":retained["row_ids"],
        }),
    )
    .await;
    assert_eq!(captured["state"], "captured");
    let preview = owner_data(
        server,
        "media_publication_preview",
        &json!({"round_id":id(round)}),
    )
    .await;
    let entry = &preview["items"][0];
    let published = owner_data(server, "media_round_publish", &json!({
        "round_id":id(round),"expected_revision":preview["round"]["revision"],
        "observed_context_token":preview["round"]["observed_context_token"],"items":[{
            "item_id":entry["item_id"],"expected_revision":entry["expected_revision"],
            "target_id":entry["target_id"],"review_basis_signature":entry["review_basis_signature"],
        }],
    })).await;
    assert_eq!(
        published["state"],
        intake["trace"]["selected_text_published"]
    );
    assert_eq!(published["manifest"]["item_count"], 1);
}

async fn park_intake(server: &Assembly, args: &Value) -> Value {
    let reply = server
        .owner_command("media_intake_preview", Some(PROJECT), args)
        .await;
    crate::assembly::response_json(reply, StatusCode::ACCEPTED)
        .await
        .1
}

async fn purge_control(server: &Assembly, project: &str, ticket: &str) {
    let trashed = scoped_owner_data(
        server,
        project,
        "task_archive",
        &json!({
            "task_id":ticket,"expected_revision":1,"action":"trash",
        }),
    )
    .await;
    let preview = scoped_owner_data(
        server,
        project,
        "task_purge_preview",
        &json!({
            "task_id":ticket,"expected_revision":trashed["revision"],
        }),
    )
    .await;
    assert_eq!(preview["can_purge"], true);
    scoped_owner_data(server, project, "task_purge", &json!({
        "task_id":ticket,"expected_revision":trashed["revision"],"preview_digest":preview["digest"],
    })).await;
}

async fn run_parked_intake(server: &Assembly, pending: &Value) -> Value {
    let operation = pending["operation_id"].as_str().unwrap();
    let updated = sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()
         WHERE project_id=$1 AND kind='operation' AND target_id=$2 AND state='ready'",
    )
    .bind(PROJECT)
    .bind(operation)
    .execute(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    server
        .wait_for_terminal(&server.db.owner, Some(PROJECT), pending)
        .await
}
