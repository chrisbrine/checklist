use super::work::{queued_ticket, seed_project};
use crate::{
    assembly::{Assembly, binding, json_response, response_json, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_store::identity::Credentials;
use reqwest::{Response, StatusCode, header};
use serde_json::{Value, json};

const AUTHORING: &str = include_str!("../../fixtures/3Ga/scoped-authoring.json");
const INTAKE: &str = include_str!("../../fixtures/3Gb/intake.json");
const DECISIONS: &str = include_str!("../../fixtures/3Gc/scenarios.json");
const CAPS: &[&str] = &[
    "media_type_get",
    "media_type_list",
    "media_type_create",
    "media_round_create",
    "media_round_get",
    "media_item_create",
    "media_intake_preview",
    "media_intake_get",
    "media_intake_revise",
    "media_intake_confirm",
    "media_intake_capture",
    "media_round_publish",
    "media_decide",
];

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires two live project deletion operations on the assembled worker"
)]
async fn two_projects_reach_their_own_round_deletion_receipts() {
    use std::time::Duration;

    let mut server = Assembly::start().await;
    seed_project(&server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let draft_args = &step(&authoring, "draft")["params"];
    let left = canceled_round(&server, PROJECT, "First independent deletion", draft_args).await;
    let right = canceled_round(
        &server,
        OTHER_PROJECT,
        "Second independent deletion",
        draft_args,
    )
    .await;
    let import = "exact-round-import";
    let unrelated = "different-round-import";
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ('round-import-anchor',$1,1,'media_attachment_owner','active',
                 '{\"owner_kind\":\"media_intake\",\"owner_id\":\"round-import-intake\"}'),
                ($2,$1,1,'attachment_import','repair_required',
                 '{\"attachment_owner_id\":\"round-import-anchor\",\"attachment_owner_kind\":\"media_intake\",\"attachment_id\":\"not-yet-present\",\"objects\":[]}'),
                ($3,$1,1,'attachment_import','repair_required','{}')",
    )
    .bind(PROJECT)
    .bind(import)
    .bind(unrelated)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         VALUES('round-import-intake',$1,1,'media_intake',$2,
                '{\"attachment_owner_id\":\"round-import-anchor\"}')",
    )
    .bind(PROJECT)
    .bind(id(&left))
    .execute(&server.db.pool)
    .await
    .unwrap();
    let args = |round: &Value| {
        json!({
            "round_id":id(round),"expected_revision":round["revision"],
            "reason":"Retire this synthetic round only.",
        })
    };
    let left_args = args(&left);
    let right_args = args(&right);
    let (left_reply, right_reply) = tokio::join!(
        server.owner_command("media_round_delete", Some(PROJECT), &left_args),
        server.owner_command("media_round_delete", Some(OTHER_PROJECT), &right_args),
    );
    let owner = &server.db.owner;
    let (_, accepted) = response_json(left_reply, StatusCode::ACCEPTED).await;
    let left_id = accepted["operation_id"].as_str().unwrap();
    assert_eq!(right_reply.status(), StatusCode::ACCEPTED);
    let (right_status, right) = server
        .terminal(owner, Some(OTHER_PROJECT), right_reply)
        .await;
    assert_eq!(right_status, StatusCode::OK, "{}", right["error"]["code"]);
    let wait_receipt = "SELECT details->>'import_id' FROM checklist.internal_receipts
        WHERE project_id=$1 AND subject_id=$2 AND family='media_delete_wait' AND state='waiting'";
    let pool = server.db.pool.clone();
    let waiting = || {
        sqlx::query_scalar::<_, String>(wait_receipt)
            .bind(PROJECT)
            .bind(left_id)
            .fetch_optional(&pool)
    };
    // The executor commits up to four deletion phases per turn, with a
    // two-second defer between turns before it can park on the import.
    let blocker = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(blocker) = waiting().await.unwrap() {
                break blocker;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    let blocker = match blocker {
        Ok(blocker) => blocker,
        Err(_) => {
            let operation = server
                .wait_operation(owner, left_id, Some(PROJECT), "0")
                .await;
            let job: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT state,last_error_code FROM checklist.worker_jobs
                 WHERE project_id=$1 AND kind='operation' AND target_id=$2",
            )
            .bind(PROJECT)
            .bind(left_id)
            .fetch_optional(&server.db.pool)
            .await
            .unwrap();
            panic!(
                "deletion did not park: outcome {}, error {}, worker job {job:?}",
                operation["command_outcome"], operation["error"]["code"]
            );
        }
    };
    assert_eq!(blocker, import);
    server.stop_http();
    server.restart_http_in_place().await;
    assert_eq!(waiting().await.unwrap().as_deref(), Some(import));
    let owner = &server.db.owner;
    let settle = |job: &str| {
        sqlx::query(
            "UPDATE checklist.storage_jobs SET state='settled' WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(job.to_owned())
        .execute(&pool)
    };
    assert_eq!(settle(unrelated).await.unwrap().rows_affected(), 1);
    assert_eq!(waiting().await.unwrap().as_deref(), Some(import));
    let parked = server
        .wait_operation(owner, left_id, Some(PROJECT), "0")
        .await;
    assert_eq!(parked["wait"]["finished"], false);
    assert_eq!(parked["data"]["waiting_reason"], "media_import_recovery");
    let publication = hold_deletion_publication(&pool).await;
    assert_eq!(settle(import).await.unwrap().rows_affected(), 1);
    assert!(waiting().await.unwrap().is_none());
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let partial: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.storage_jobs
                 WHERE project_id=$1 AND cause='media_round_delete' AND state='deleting'
                   AND summary->>'operation'=$2 AND summary->>'phase'='remove'
                   AND (details->>'removed_records')::bigint>0)",
            )
            .bind(PROJECT)
            .bind(left_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            if partial {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("a deletion page committed before the final publication boundary");
    server.stop_http();
    publication.rollback().await.unwrap();
    let (member, family): (String, String) = sqlx::query_as(
        "SELECT member->>0,member->>1 FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='delete_members'
         CROSS JOIN LATERAL jsonb_array_elements(i.descriptor->'members') AS page(member)
         WHERE j.project_id=$1 AND j.cause='media_round_delete' AND j.summary->>'operation'=$2
           AND member->>0<>$3 ORDER BY i.ordinal,member->>0 LIMIT 1",
    )
    .bind(PROJECT)
    .bind(left_id)
    .bind(id(&left))
    .fetch_one(&pool)
    .await
    .expect("the stopped process committed one or more graph erasures");
    let late = late_deletion_event(&pool, PROJECT, &member, &family).await;
    let control = late_deletion_event(&pool, PROJECT, "other-retained-round", "media_round").await;
    server.restart_http_in_place().await;
    let owner = &server.db.owner;
    let left = tokio::time::timeout(Duration::from_secs(55), async {
        loop {
            // Keep each request inside the listener's 15-second idle budget.
            let reply = server
                .wait_operation(owner, left_id, Some(PROJECT), "2")
                .await;
            if reply["wait"]["finished"] == true {
                break reply;
            }
        }
    })
    .await
    .expect("settling the exact import resumes the original deletion");
    assert!(left["error"].is_null(), "{}", left["error"]["code"]);
    assert_eq!(left["operation_id"], accepted["operation_id"]);
    assert_ne!(left["operation_id"], right["operation_id"]);
    for (project, result, expected) in [
        (PROJECT, left, left_args),
        (OTHER_PROJECT, right, right_args),
    ] {
        let round = expected["round_id"].as_str().unwrap();
        let (tombstones,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM checklist.media_records
                 WHERE project_id=$1 AND id=$2 AND family='media_round' AND state='tombstone'",
        )
        .bind(project)
        .bind(round)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        assert_eq!(tombstones, 1, "operation {}", result["operation_id"]);
    }
    let history = |event| {
        sqlx::query_as::<_, (String, String, Value)>(
            "SELECT kind,visibility,payload FROM checklist.events WHERE id=$1",
        )
        .bind(event)
        .fetch_one(&pool)
    };
    assert_eq!(
        history(late).await.unwrap(),
        ("media_history_redacted".into(), "purged".into(), json!({}))
    );
    assert_eq!(
        history(control).await.unwrap(),
        (
            "media_fixture".into(),
            "project".into(),
            json!({"fixture":"late content"})
        )
    );
}

async fn hold_deletion_publication(
    pool: &sqlx::PgPool,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    // The disposable database blocks only the transition from persisted
    // graph removal to the publication turn. No production pause is needed.
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.pause_test_media_publish() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
            IF OLD.cause='media_round_delete' AND NEW.state='deleting'
                AND NEW.summary->>'phase'='publish' THEN
              PERFORM pg_advisory_xact_lock(17228,18765);
            END IF;
            RETURN NEW;
         END;
         $$;
         CREATE TRIGGER pause_test_media_publish BEFORE UPDATE ON checklist.storage_jobs
         FOR EACH ROW EXECUTE FUNCTION checklist.pause_test_media_publish()",
    ).execute(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(17228,18765)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn late_deletion_event(
    pool: &sqlx::PgPool,
    project: &str,
    member: &str,
    family: &str,
) -> String {
    let event = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,statement_timestamp() AS at
         ), keys AS (
            INSERT INTO checklist.event_ids(id,seq,occurred_at)
            SELECT $2,event_head,at FROM clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,$3,'fixture','media_fixture',$4,'project',
                '{\"fixture\":\"late content\"}' FROM keys",
    )
    .bind(project).bind(&event).bind(member).bind(family).execute(pool).await.unwrap();
    event
}

pub(super) async fn canceled_round(
    server: &Assembly,
    project: &str,
    title: &str,
    args: &Value,
) -> Value {
    let draft = draft_round(server, project, title, args).await;
    let result = scoped_owner_data(server, project, "media_round_cancel", &json!({
        "round_id":id(&draft),"expected_revision":draft["revision"],"reason":"Synthetic terminal round.",
    })).await;
    assert_eq!(result["state"], "canceled");
    result
}

async fn draft_round(server: &Assembly, project: &str, title: &str, args: &Value) -> Value {
    let draft = scoped_owner_data(server, project, "media_type_create", args).await;
    scoped_owner_data(server, project, "media_type_adopt", &json!({
        "type_id":id(&draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    })).await;
    scoped_owner_data(
        server,
        project,
        "media_round_create",
        &json!({
            "type_id":id(&draft),"title":title,
        }),
    )
    .await
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the deferred media page save and project removal fence"
)]
async fn deferred_snapshot_save_rejects_an_advanced_removal_fence() {
    use std::time::Duration;

    let server = Assembly::start().await;
    seed_project(&server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let round = draft_round(
        &server,
        PROJECT,
        "Snapshot race",
        &step(&authoring, "draft")["params"],
    )
    .await;
    for title in ["First page", "Second page"] {
        owner_data(
            &server,
            "media_item_create",
            &json!({"round_id":id(&round),"title":title}),
        )
        .await;
    }
    let read = || {
        server.get_query(
            "/v1/queries/media_item_page",
            &server.db.owner,
            &[
                ("project_id", PROJECT),
                ("round_id", id(&round)),
                ("limit", "1"),
            ],
        )
    };
    let (_, control) = json_response(read(), StatusCode::OK).await;
    assert!(
        control["data"]["next_cursor"].is_string(),
        "two-item control must page"
    );
    let mut purge = server.db.pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *purge)
        .await
        .unwrap();
    sqlx::query(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .execute(&mut *purge)
    .await
    .unwrap();
    let advance =
        async {
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname=current_database()
                       AND wait_event_type='Lock'
                       AND $1=ANY(pg_blocking_pids(pid)))",
                ).bind(blocker).fetch_one(&server.db.pool).await.unwrap();
                    if waiting {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("deferred save waited for the project fence");
            sqlx::query(
                "UPDATE checklist.project_removal_fences SET epoch=epoch+1 WHERE project_id=$1",
            )
            .bind(PROJECT)
            .execute(&mut *purge)
            .await
            .unwrap();
            purge.commit().await.unwrap();
        };
    let read_during_purge = send(read());
    tokio::pin!(read_during_purge);
    tokio::select! {
        () = advance => (),
        early = &mut read_during_purge => {
            let status = early.status();
            let result: Value = serde_json::from_slice(&early.bytes().await.unwrap()).unwrap();
            panic!("media page finished before the removal fence: {status} {}", result["error"]["code"]);
        }
    }
    let stale = read_during_purge.await;
    failure(stale, &json!("CURSOR_RESET")).await;
    let saved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.query_snapshots")
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(saved, 1);
    let (_, fresh) = json_response(read(), StatusCode::OK).await;
    assert!(fresh["data"]["next_cursor"].is_string());
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed media decisions and ordinary ticket message routing"
)]
async fn linked_media_results_follow_each_ticket_and_send_only_changes() {
    let swift = crate::assembly::reference::paired("3Gc-linked-results");
    let server = Assembly::start().await;
    seed_project(&server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let first = queued_ticket(&server, "Round destination").await;
    let second = queued_ticket(&server, "Item destination").await;
    let capabilities = &["work_claim", "session_inbox"];
    let (key, machine) = server.machine(capabilities).await;
    let holder = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "media-result-holder", capabilities),
        )
        .await;
    let claim = agent(
        &server,
        &holder,
        "work_claim",
        &json!({"task_id":first,"expected_revision":1}),
    )
    .await;
    queued_data(&server, &holder, claim).await;
    let draft = owner_data(
        &server,
        "media_type_create",
        &step(&authoring, "draft")["params"],
    )
    .await;
    owner_data(&server, "media_type_adopt", &json!({
        "type_id":id(&draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    })).await;
    let round = owner_data(
        &server,
        "media_round_create",
        &json!({
            "type_id":id(&draft),"title":"Results round","task_id":first,
        }),
    )
    .await;
    let round_id = id(&round);
    let mut args = step(&authoring, "initial-item")["params"].clone();
    args["round_id"] = json!(round_id);
    args["title"] = json!("First selection");
    let alpha = owner_data(&server, "media_item_create", &args).await;
    args["title"] = json!("Second selection");
    let beta = owner_data(&server, "media_item_create", &args).await;
    owner_data(&server, "media_item_link_task", &json!({
        "round_id":round_id,"item_id":id(&beta),"expected_revision":beta["revision"],"task_id":second,
    })).await;
    let preview = owner_data(
        &server,
        "media_publication_preview",
        &json!({"round_id":round_id}),
    )
    .await;
    let members = preview["items"].as_array().unwrap();
    let selection: Vec<_> = members.iter().map(|item| json!({
        "item_id":item["item_id"],"target_id":item["target_id"],
        "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"],
    })).collect();
    let open = owner_data(
        &server,
        "media_round_publish",
        &json!({
            "round_id":round_id,"expected_revision":preview["round"]["revision"],
            "observed_context_token":preview["round"]["observed_context_token"],"items":selection,
        }),
    )
    .await;
    let mut decisions = Vec::new();
    for item in [&alpha, &beta] {
        let (_, current) = json_response(
            server.get_query(
                "/v1/queries/media_item_get",
                &server.db.owner,
                &[
                    ("project_id", PROJECT),
                    ("round_id", round_id),
                    ("item_id", id(item)),
                ],
            ),
            StatusCode::OK,
        )
        .await;
        let target = &current["data"]["target"];
        decisions.push(json!({
            "item_id":id(item),"expected_revision":current["data"]["revision"],
            "target_id":target["id"],"winner_id":target["candidate_ids"][0],
            "review_basis_signature":target["review_basis_signature"],
        }));
    }
    let decision = json!({
        "round_id":round_id,"expected_revision":open["revision"],
        "observed_context_token":open["observed_context_token"],"manifest_id":open["manifest"]["id"],
        "manifest_digest":open["manifest"]["digest"],"disposition":"accepted","items":decisions,
    });
    let decided = apply_reserved_bulk(&server, &decision).await;
    let view = || {
        server.get_query(
            "/v1/queries/media_round_header",
            &server.db.owner,
            &[("project_id", PROJECT), ("round_id", round_id)],
        )
    };
    let (_, current) = json_response(view(), StatusCode::OK).await;
    let sent = owner_data(
        &server,
        "media_round_send_result",
        &json!({
            "round_id":round_id,"expected_revision":current["data"]["revision"],
        }),
    )
    .await;
    assert_eq!(sent["changed_only"], false);
    assert_eq!(sent["unsent_item_count"], 0);
    assert_eq!(sent["sends"].as_array().unwrap().len(), 2);
    let mut initial = Vec::new();
    for (task, own, other) in [
        (&first, "First selection", "Second selection"),
        (&second, "Second selection", "First selection"),
    ] {
        let row = sent["sends"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == *task)
            .unwrap();
        let message = row["message_id"].as_str().unwrap();
        if task == &first {
            assert_eq!(row["delivery_state"], "queued");
            assert_eq!(row["recipients"].as_array().unwrap().len(), 1);
            assert_eq!(row["recipients"][0]["session_id"], holder.issuer_id);
            super::assert_deliveries(&server, message, "queued", &[(&holder, "handler")]).await;
        } else {
            assert_eq!(row["delivery_state"], "saved_for_pickup");
            assert_eq!(row["recipients"], json!([]));
            super::assert_deliveries(&server, message, "queued", &[]).await;
        }
        assert_eq!(row["item_count"], 1);
        let (body, trusted): (String, bool) = sqlx::query_as(
            "SELECT body,author_kind='owner' AND owner_proof_id IS NOT NULL
             FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
        )
        .bind(PROJECT)
        .bind(task)
        .bind(row["message_id"].as_str().unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        assert!(body.contains(own));
        assert!(!body.contains(other));
        assert!(trusted);
        initial.push(
            json!({"state":row["delivery_state"],"items":row["item_count"],
            "own_only":body.contains(own) && !body.contains(other),"owner_origin":trusted}),
        );
    }
    if let Some(swift) = &swift {
        assert_eq!(json!(initial), swift["initial"]);
        assert_eq!(sent["changed_only"], swift["changed_only_initial"]);
    }
    let (_, current) = json_response(view(), StatusCode::OK).await;
    let repeat = server
        .owner_command(
            "media_round_send_result",
            Some(PROJECT),
            &json!({
                "round_id":round_id,"expected_revision":current["data"]["revision"],
            }),
        )
        .await;
    let empty = json!("MEDIA_ROUND_NOTHING_NEW");
    failure(
        repeat,
        swift.as_ref().map_or(&empty, |value| &value["repeat"]),
    )
    .await;
    let item_view = || {
        server.get_query(
            "/v1/queries/media_item_get",
            &server.db.owner,
            &[
                ("project_id", PROJECT),
                ("round_id", round_id),
                ("item_id", id(&beta)),
            ],
        )
    };
    let (_, item) = json_response(item_view(), StatusCode::OK).await;
    owner_data(&server, "media_item_link_task", &json!({
        "round_id":round_id,"item_id":id(&beta),"expected_revision":item["data"]["revision"],"task_id":null,
    })).await;
    let (_, item) = json_response(item_view(), StatusCode::OK).await;
    let (_, current) = json_response(view(), StatusCode::OK).await;
    let decision = decided["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["item_id"] == id(&beta))
        .unwrap();
    owner_data(&server, "media_decision_withdraw", &json!({
        "round_id":round_id,"expected_revision":current["data"]["revision"],
        "observed_context_token":current["data"]["observed_context_token"],
        "manifest_id":open["manifest"]["id"],"manifest_digest":open["manifest"]["digest"],
        "items":[{"item_id":id(&beta),"expected_revision":item["data"]["revision"],"decision_id":decision["id"]}],
    })).await;
    let (_, current) = json_response(view(), StatusCode::OK).await;
    let sent = owner_data(
        &server,
        "media_round_send_result",
        &json!({
            "round_id":round_id,"expected_revision":current["data"]["revision"],
        }),
    )
    .await;
    assert_eq!(sent["changed_only"], true);
    assert_eq!(sent["sends"].as_array().unwrap().len(), 1);
    assert_eq!(sent["sends"][0]["task_id"], second);
    let body: String = sqlx::query_scalar(
        "SELECT body FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(PROJECT)
    .bind(second)
    .bind(sent["sends"][0]["message_id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(body.contains("Second selection: Pending — decision withdrawn"));
    if let Some(swift) = &swift {
        assert_eq!(sent["changed_only"], swift["changed_only_after_withdrawal"]);
        assert_eq!(
            json!(body.contains("Second selection: Pending — decision withdrawn")),
            swift["withdrawn_text"]
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled ordinary/document media routes"
)]
async fn authoring_draft_scope_etag_and_exact_immutable_candidate() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let fixture: Value = serde_json::from_str(AUTHORING).unwrap();
    let swift = crate::assembly::reference::paired("3Ga");
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "media-authoring", CAPS))
        .await;

    let author = &server.db.owner;
    let draft = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_type_create",
                Some(PROJECT),
                &step(&fixture, "draft")["params"],
            )
            .await,
    )
    .await;
    let type_id = id(&draft);
    let scoped_query = || {
        server.get_query(
            "/v1/queries/media_type_get",
            &worker,
            &[("project_id", PROJECT), ("type_id", type_id)],
        )
    };
    let refusal = send(scoped_query()).await;
    failure(refusal, &step(&fixture, "draft-hidden")["code"]).await;
    let adopted = queued_data(&server, &server.db.owner, server.owner_command("media_type_adopt", Some(PROJECT), &json!({
        "type_id":type_id, "expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"], "observed_type_token":draft["observed_type_token"],
    })).await).await;
    assert_eq!(adopted["adopted_revision_id"], draft["draft_revision_id"]);
    let (headers, safe) = json_response(scoped_query(), StatusCode::OK).await;
    assert_eq!(safe["data"]["type_revision_id"], draft["draft_revision_id"]);
    for omitted in [
        "adoptions",
        "author",
        "record_references",
        "observed_type_token",
        "draft_revision",
    ] {
        assert!(
            safe["data"].get(omitted).is_none(),
            "worker leaked {omitted}"
        );
    }
    let unchanged =
        send(scoped_query().header(header::IF_NONE_MATCH, &headers[header::ETAG])).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);

    let round = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_round_create",
                Some(PROJECT),
                &json!({
                    "type_id":type_id,"title":"Synthetic exact-media round",
                }),
            )
            .await,
    )
    .await;
    let mut args = step(&fixture, "initial-item")["params"].clone();
    args["round_id"] = json!(id(&round));
    let item = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command("media_item_create", Some(PROJECT), &args)
            .await,
    )
    .await;
    let (_, readback) = json_response(
        server.get_query(
            "/v1/queries/media_item_get",
            author,
            &[
                ("project_id", PROJECT),
                ("round_id", id(&round)),
                ("item_id", id(&item)),
            ],
        ),
        StatusCode::OK,
    )
    .await;
    let candidate = &readback["data"]["candidates"][0]["slots"][0];
    let paired = match &swift {
        Some(observed) => &observed["candidate-exact"]["check"],
        None => &step(&fixture, "candidate-exact")["expect"],
    };
    assert_eq!(candidate["sha256"], paired["candidates.0.slots.0.sha256"]);
    assert_eq!(candidate["text"], paired["candidates.0.slots.0.text"]);
    assert_eq!(
        candidate["encoding"],
        paired["candidates.0.slots.0.encoding"]
    );

    let foreign = send(
        server
            .get_query(
                "/v1/queries/media_type_get",
                author,
                &[("project_id", OTHER_PROJECT), ("type_id", type_id)],
            )
            .header(header::IF_NONE_MATCH, &headers[header::ETAG]),
    )
    .await;
    failure(foreign, &step(&fixture, "foreign-type")["code"]).await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled media authoring, intake and decision routes"
)]
async fn frozen_intake_refuses_unconfirmed_selection_then_publishes_exact_owner_choice() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut fixture: Value = serde_json::from_str(INTAKE).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gb-frozen") {
        fixture["trace"] = swift;
    }
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let mut decisions: Value = serde_json::from_str(DECISIONS).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gc") {
        decisions["trace"] = swift;
    }
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "media-intake", CAPS))
        .await;
    let peer = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "media-intake-peer", CAPS),
        )
        .await;

    let draft = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_type_create",
                Some(PROJECT),
                &step(&authoring, "draft")["params"],
            )
            .await,
    )
    .await;
    queued_data(&server, &server.db.owner, server.owner_command("media_type_adopt", Some(PROJECT), &json!({
        "type_id":id(&draft), "expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"], "observed_type_token":draft["observed_type_token"],
    })).await).await;
    let round = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_round_create",
                Some(PROJECT),
                &json!({
                    "type_id":id(&draft), "title":"Frozen intake",
                }),
            )
            .await,
    )
    .await;
    let intake = queued_data(
        &server,
        &worker,
        agent(
            &server,
            &worker,
            "media_intake_preview",
            &json!({"round_id":id(&round),"text":fixture["text"]}),
        )
        .await,
    )
    .await;
    assert_eq!(intake["rows"][0]["sha256"], fixture["sha256_first"]);
    assert_eq!(
        intake["rows"][2]["status"],
        fixture["trace"]["duplicate_status"]
    );
    let denial = send(server.get_query(
        "/v1/queries/media_intake_get",
        &peer,
        &[("project_id", PROJECT), ("intake_id", id(&intake))],
    ))
    .await;
    failure(denial, &json!("FORBIDDEN")).await;
    let premature = agent(&server, &worker, "media_intake_capture", &json!({
        "intake_id":id(&intake),"expected_revision":intake["revision"],"plan_id":intake["plan_id"],
        "row_ids":[intake["rows"][0]["id"]],
    })).await;
    queued_failure(
        &server,
        &worker,
        premature,
        &fixture["trace"]["capture_before_confirm"],
    )
    .await;

    let revised = queued_data(
        &server,
        &worker,
        agent(
            &server,
            &worker,
            "media_intake_revise",
            &json!({
                "intake_id":id(&intake),"expected_revision":intake["revision"],
                "resolutions":[{"row_id":intake["rows"][2]["id"],"disposition":"skip"}],
            }),
        )
        .await,
    )
    .await;
    assert!(revised["plan_id"] != intake["plan_id"] && revised["row_ids"] == intake["row_ids"]);
    let confirmed = queued_data(
        &server,
        &worker,
        agent(
            &server,
            &worker,
            "media_intake_confirm",
            &json!({
                "intake_id":id(&revised),"expected_revision":revised["revision"],
                "plan_id":revised["plan_id"],"plan_digest":revised["plan"]["digest"],
            }),
        )
        .await,
    )
    .await;
    let captured = queued_data(&server, &worker,agent(&server, &worker, "media_intake_capture", &json!({
        "intake_id":id(&confirmed),"expected_revision":confirmed["revision"],"plan_id":confirmed["plan_id"],
        "row_ids":[intake["rows"][0]["id"],intake["rows"][1]["id"],intake["rows"][3]["id"]],
    })).await).await;
    assert_eq!(captured["state"], fixture["trace"]["ready"]);

    let preview = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_publication_preview",
                Some(PROJECT),
                &json!({
                    "round_id":id(&round),
                }),
            )
            .await,
    )
    .await;
    let selected: Vec<Value> = preview["items"].as_array().expect("frozen selection").iter()
        .map(|item| json!({"item_id":item["item_id"],"target_id":item["target_id"],
            "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"]}))
        .collect();
    assert_eq!(
        selected.len() as u64,
        fixture["trace"]["published_items"].as_u64().unwrap()
    );
    let publish = json!({"round_id":id(&round),"expected_revision":preview["round"]["revision"],
        "observed_context_token":preview["round"]["observed_context_token"], "items":selected});
    let denied = agent(&server, &worker, "media_round_publish", &publish).await;
    queued_failure(
        &server,
        &worker,
        denied,
        &decisions["trace"]["worker_publish"],
    )
    .await;
    let open = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command("media_round_publish", Some(PROJECT), &publish)
            .await,
    )
    .await;
    assert_eq!(open["state"], fixture["trace"]["published"]);
    assert_eq!(
        open["manifest"]["item_count"],
        fixture["trace"]["published_items"]
    );
    let mut inspected = Vec::with_capacity(selected.len());
    for expected in &selected {
        let item_id = expected["item_id"].as_str().unwrap();
        let (_, current) = json_response(
            server.get_query(
                "/v1/queries/media_item_get",
                &server.db.owner,
                &[
                    ("project_id", PROJECT),
                    ("round_id", id(&round)),
                    ("item_id", item_id),
                ],
            ),
            StatusCode::OK,
        )
        .await;
        assert_eq!(current["data"]["id"], expected["item_id"]);
        assert_eq!(
            current["data"]["target"]["published_from_target_id"],
            expected["target_id"]
        );
        assert_eq!(
            current["data"]["target"]["review_basis_signature"],
            expected["review_basis_signature"]
        );
        inspected.push(current);
    }
    let item = selected[0]["item_id"].as_str().expect("selected item");
    let current = &inspected[0];
    let target = &current["data"]["target"];
    assert_eq!(target["published_from_target_id"], selected[0]["target_id"]);
    let decision = json!({
        "round_id":id(&round),"expected_revision":open["revision"],
        "observed_context_token":open["observed_context_token"],
        "manifest_id":open["manifest"]["id"],"manifest_digest":open["manifest"]["digest"],
        "disposition":"accepted","items":[{
            "item_id":item,"expected_revision":current["data"]["revision"],
            "target_id":target["id"],"winner_id":target["candidate_ids"][0],
            "review_basis_signature":target["review_basis_signature"],
        }],
    });
    let mut stale = decision.clone();
    stale["items"][0]["target_id"] = selected[0]["target_id"].clone();
    failure(
        server
            .owner_command("media_decide", Some(PROJECT), &stale)
            .await,
        &decisions["trace"]["changed_target"],
    )
    .await;
    failure(
        agent(&server, &worker, "media_decide", &decision).await,
        &decisions["trace"]["worker_decision"],
    )
    .await;
    let accepted = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command("media_decide", Some(PROJECT), &decision)
            .await,
    )
    .await;
    let accepted = &accepted["decisions"][0];
    assert_eq!(
        accepted["disposition"],
        decisions["trace"]["first_decision"]
    );
    assert_eq!(accepted["winner_id"], target["candidate_ids"][0]);
    assert_eq!(accepted["origin"], "human_ui");
}

async fn agent(server: &Assembly, caller: &Credentials, method: &str, args: &Value) -> Response {
    let admission = server.mint(caller).await;
    send(server.command(method, Some(PROJECT), args, caller, &admission)).await
}

async fn owner_data(server: &Assembly, method: &str, args: &Value) -> Value {
    scoped_owner_data(server, PROJECT, method, args).await
}

async fn apply_reserved_bulk(server: &Assembly, decision: &Value) -> Value {
    use checklist_domain::identity::Envelope;
    use uuid::Uuid;

    let plan = owner_data(server, "media_bulk_prepare", decision).await;
    let chunk = &plan["chunks"][0];
    let id = Uuid::parse_str(chunk["command_id"].as_str().unwrap()).unwrap();
    let args = json!({"operation_id":plan["id"],"chunk_id":chunk["id"]});
    let owner = &server.db.owner;
    let request = |id, proof: &Envelope| {
        let mut body = args.clone();
        body["project_id"] = json!(PROJECT);
        body["command_id"] = json!(id);
        let request = server
            .request(reqwest::Method::POST, "/v1/commands/media_bulk_apply")
            .bearer_auth(&owner.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        sign(request, owner, proof, &server.db.owner_key)
    };
    let unrelated = Uuid::new_v4();
    let proof = server
        .owner_headers_for_id("media_bulk_apply", Some(PROJECT), &args, unrelated)
        .await;
    let (_, denied) = json_response(request(unrelated, &proof), StatusCode::CONFLICT).await;
    assert_eq!(denied["error"]["code"], "COMMAND_ADMISSION_REQUIRED");

    let proof = server
        .owner_headers_for_id("media_bulk_apply", Some(PROJECT), &args, id)
        .await;
    let (_, committed) = json_response(request(id, &proof), StatusCode::OK).await;
    assert_eq!(committed["command_id"], json!(id));
    assert_eq!(committed["data"]["chunk"]["state"], "committed");
    assert_eq!(committed["data"]["chunk"]["command_id"], json!(id));
    let (_, replay) = json_response(request(id, &proof), StatusCode::OK).await;
    assert_eq!(replay, committed);
    committed["data"].clone()
}

async fn scoped_owner_data(server: &Assembly, project: &str, method: &str, args: &Value) -> Value {
    let response = server.owner_command(method, Some(project), args).await;
    let (status, result) = server
        .terminal(&server.db.owner, Some(project), response)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{method}: {}",
        result["error"]["code"]
    );
    result["data"].clone()
}

async fn queued_data(server: &Assembly, caller: &Credentials, response: Response) -> Value {
    let (status, result) = server.terminal(caller, Some(PROJECT), response).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "queued media result: {}",
        result["error"]["code"].as_str().unwrap_or("no-code")
    );
    result["data"].clone()
}

async fn queued_failure(server: &Assembly, caller: &Credentials, response: Response, code: &Value) {
    let (status, result) = server.terminal(caller, Some(PROJECT), response).await;
    assert!(!status.is_success());
    assert_eq!(&result["error"]["code"], code);
}

async fn failure(response: Response, code: &Value) {
    assert!(!response.status().is_success());
    let value: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(&value["error"]["code"], code);
}

fn step<'a>(fixture: &'a Value, name: &str) -> &'a Value {
    fixture["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == name)
        .expect("paired media fixture step")
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("fixture record ID")
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires verified selected-file intake through the assembled storage worker"
)]
async fn selected_media_intake_reads_the_existing_garage_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let title = "Synthetic selected source";
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let mut intake: Value = serde_json::from_str(INTAKE).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gb-fence") {
        intake["trace"] = swift;
    }
    let input = intake["selected_text"].as_str().unwrap().as_bytes();
    let owner = &server.db.owner;
    let uploaded = super::storage::upload(&server, None, "selected.txt", "media", input).await;
    let draft = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_type_create",
                Some(PROJECT),
                &step(&authoring, "draft")["params"],
            )
            .await,
    )
    .await;
    queued_data(&server, &server.db.owner, server.owner_command("media_type_adopt", Some(PROJECT), &json!({
        "type_id":id(&draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    })).await).await;
    let round = queued_data(
        &server,
        &server.db.owner,
        server
            .owner_command(
                "media_round_create",
                Some(PROJECT),
                &json!({
                    "type_id":id(&draft),"title":title,
                }),
            )
            .await,
    )
    .await;
    let forbidden_path = server
        .owner_command(
            "media_intake_preview",
            Some(PROJECT),
            &json!({
                "round_id":id(&round),"sources":[{"path":"/synthetic/local-only.txt"}],
            }),
        )
        .await;
    queued_failure(&server, owner, forbidden_path, &json!("INVALID_INPUT")).await;
    let selected = server
        .owner_command(
            "media_intake_preview",
            Some(PROJECT),
            &json!({
                "round_id":id(&round),"sources":[{"object_id":uploaded["object_id"]}],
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
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'fixture-epic','ID-E1',1,'Synthetic foreign scope')",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'queued',1,'queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let same = queued_ticket(&server, "Unrelated purge control").await;
    let foreign = scoped_owner_data(
        &server,
        OTHER_PROJECT,
        "task_create",
        &json!({
            "epic_id":"fixture-epic","title":"Foreign purge control",
        }),
    )
    .await;
    let literal_round = owner_data(
        &server,
        "media_round_create",
        &json!({
            "type_id":id(&draft),"title":"Literal intake control",
        }),
    )
    .await;
    let args = json!({"round_id":id(&round),"sources":[{"object_id":uploaded["object_id"]}]});
    for (project, ticket, key) in [
        (PROJECT, same.as_str(), "selected_same_project"),
        (OTHER_PROJECT, id(&foreign), "selected_foreign_project"),
    ] {
        let pending = park_intake(&server, &args).await;
        let literal = if project == OTHER_PROJECT {
            Some(
                park_intake(
                    &server,
                    &json!({"round_id":id(&literal_round),"text":intake["text"]}),
                )
                .await,
            )
        } else {
            None
        };
        purge_control(&server, project, ticket).await;
        let result = run_parked_intake(&server, &pending).await;
        assert_eq!(result["error"]["code"], intake["trace"][key]);
        let command = pending["command_id"].as_str().unwrap();
        let replay = send(server.get(&format!("/v1/commands/{command}"), owner)).await;
        failure(replay, &intake["trace"][key]).await;
        if let Some(literal) = literal {
            let result = run_parked_intake(&server, &literal).await;
            assert_eq!(
                result["data"]["state"],
                intake["trace"]["literal_foreign_project"]
            );
        }
    }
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
        &server,
        "media_intake_confirm",
        &json!({
            "intake_id":id(retained),"expected_revision":retained["revision"],
            "plan_id":retained["plan_id"],"plan_digest":retained["plan"]["digest"],
        }),
    )
    .await;
    let captured = owner_data(
        &server,
        "media_intake_capture",
        &json!({
            "intake_id":id(&confirmed),"expected_revision":confirmed["revision"],
            "plan_id":confirmed["plan_id"],"row_ids":retained["row_ids"],
        }),
    )
    .await;
    assert_eq!(captured["state"], "captured");
    let preview = owner_data(
        &server,
        "media_publication_preview",
        &json!({"round_id":id(&round)}),
    )
    .await;
    let entry = &preview["items"][0];
    let published = owner_data(&server, "media_round_publish", &json!({
        "round_id":id(&round),"expected_revision":preview["round"]["revision"],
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
        .wait_operation(&server.db.owner, operation, Some(PROJECT), "5")
        .await
}
