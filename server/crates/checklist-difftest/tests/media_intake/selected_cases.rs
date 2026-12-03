use super::*;

pub(super) async fn assert_epoch_trace(
    h: &Harness,
    transfers: &Transfers<'_>,
    fixture: &Value,
    text: &str,
) {
    let owner = User::Owner;
    let mut trace = Map::new();
    let round = h.create_round("Selected file epochs").await;
    let path_input = json!({"round_id":round["id"],"sources":[{"path":"/fixture/Selected.txt"}]});
    assert_eq!(
        h.command(owner, Method::Preview, &path_input)
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
    for (source, purge, key) in [
        (PROJECT, PROJECT, "selected_same_project"),
        (OTHER_PROJECT, OTHER_PROJECT, "selected_foreign_project"),
    ] {
        let code = assert_selected_removal(h, transfers, &round, text, source, purge).await;
        trace.insert(key.into(), code);
    }
    trace.insert(
        "literal_foreign_project".into(),
        assert_literal_ignores_foreign_removal(h, &round, text).await,
    );
    assert_selected_text_through_publish(h, transfers, text, &mut trace).await;
    assert_eq!(trace.len(), 5);
    for (key, value) in &trace {
        assert_eq!(*value, fixture["trace"][key], "{key}");
    }
    println!(
        "3Gb fence trace SHA-256 {}",
        sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

async fn assert_selected_removal(
    h: &Harness,
    transfers: &Transfers<'_>,
    round: &Value,
    text: &str,
    source: &str,
    purge: &str,
) -> Value {
    let owner = User::Owner;
    let id = transfers
        .upload(source, "Selected.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":round["id"],"sources":[{"object_id":id}]});
    let proof = h.sign(owner, Method::Preview, &args).await;
    let first = h.send(owner, Method::Preview, &args, &proof).await.unwrap();
    let operation = Uuid::parse_str(first["operation_id"].as_str().unwrap()).unwrap();
    assert_preview_operation(h, operation, &args, text).await;
    let pending = h.start(owner, Method::Preview, &first).await;
    advance_removal(h, purge).await;
    let error = h.finish(Method::Preview, pending).await.unwrap_err();
    assert!(matches!(error, Error::ResultExpired));
    let code = json!(error.code());
    assert_eq!(
        h.send(owner, Method::Preview, &args, &proof)
            .await
            .unwrap_err(),
        "COMMAND_RESULT_EXPIRED"
    );
    let records: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE family IN ('media_intake','media_intake_plan','media_intake_row')",
    ).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(records, 0);
    code
}

async fn assert_preview_operation(h: &Harness, operation: Uuid, args: &Value, text: &str) {
    let scope: String =
        sqlx::query_scalar("SELECT removal_scope FROM checklist.operations WHERE id=$1")
            .bind(operation)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    let intent: Value =
        sqlx::query_scalar("SELECT intent::jsonb FROM checklist.operations WHERE id=$1")
            .bind(operation)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    assert_eq!(&intent["args"], args);
    assert!(!intent.to_string().contains(text));
    assert_eq!(scope, "store");
}

async fn assert_literal_ignores_foreign_removal(h: &Harness, round: &Value, text: &str) -> Value {
    let owner = User::Owner;
    let literal = json!({"round_id":round["id"],"text":text});
    let proof = h.sign(owner, Method::Preview, &literal).await;
    let first = h
        .send(owner, Method::Preview, &literal, &proof)
        .await
        .unwrap();
    let pending = h.start(owner, Method::Preview, &first).await;
    advance_removal(h, OTHER_PROJECT).await;
    h.finish(Method::Preview, pending).await.unwrap();
    let result = h
        .send(owner, Method::Preview, &literal, &proof)
        .await
        .unwrap();
    result["data"]["state"].clone()
}

async fn assert_selected_text_through_publish(
    h: &Harness,
    transfers: &Transfers<'_>,
    text: &str,
    trace: &mut Map<String, Value>,
) {
    let owner = User::Owner;
    let separate = h.create_round("One exact selected original").await;
    let id = transfers
        .upload(PROJECT, "Selected.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":separate["id"],"sources":[{"object_id":id}]});
    let intake = h.command(owner, Method::Preview, &args).await.unwrap();
    assert_eq!(intake["rows"][0]["sha256"], sha256(text.as_bytes()));
    assert_eq!(intake["rows"][0]["object_id"], id.to_string());
    let intake = h
        .command(owner, Method::Confirm, &commands::confirm(&intake))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&intake, intake["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(captured["state"], "captured");
    let result = publish_selected_text_as_worker(h, separate["id"].as_str().unwrap()).await;
    let raw: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE family='media_candidate' AND round_id=$1",
    ).bind(separate["id"].as_str().unwrap()).fetch_one(&h.fixture.pool).await.unwrap();
    assert!(raw["slots"][0].get("text").is_none());
    assert_eq!(raw["slots"][0]["object_id"], id.to_string());
    assert_eq!(raw["slots"][0]["sha256"], sha256(text.as_bytes()));

    trace.insert(
        "selected_text_sha256".into(),
        raw["slots"][0]["sha256"].clone(),
    );
    trace.insert("selected_text_published".into(), result["state"].clone());
}

async fn publish_selected_text_as_worker(h: &Harness, round: &str) -> Value {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let preview = h.worker_round(User::Worker, round).await;
    let row = &preview["items"][0];
    let item_preview = &row["publication_preview"];
    assert_eq!(item_preview["publication_ready"], true);
    let worker_publish = json!({"round_id":preview["id"],"expected_revision":preview["revision"],
    "observed_context_token":preview["observed_context_token"],"items":[{
        "item_id":row["item_id"],"expected_revision":row["expected_revision"],
        "target_id":item_preview["target_id"],"review_basis_signature":item_preview["review_basis_signature"]
    }]});
    let result = h
        .command(User::Worker, Method::Publish, &worker_publish)
        .await
        .unwrap();
    assert_eq!(result["state"], "open");
    result
}

pub(super) struct ArbitraryText {
    round: String,
    text: String,
    object: Uuid,
    intake: Value,
    rows: Value,
}

pub(super) async fn prepare_arbitrary_text(
    h: &Harness,
    transfers: &Transfers<'_>,
) -> ArbitraryText {
    let owner = User::Owner;
    let extra = h
        .create_round("Verify text bytes unknown to the fixture")
        .await;
    let unknown_text = format!("Leading spaces  \r\n€ {}\r\n", Uuid::new_v4());
    let unknown = transfers
        .upload(PROJECT, "Arbitrary.MD", unknown_text.as_bytes())
        .await;
    let invalid = transfers
        .upload(PROJECT, "Invalid.txt", &[0x66, 0xff])
        .await;
    let exact = h
        .command(
            owner,
            Method::Preview,
            &json!({"round_id":extra["id"],
        "sources":[{"object_id":unknown},{"object_id":invalid}]}),
        )
        .await
        .unwrap();
    let row = exact["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["object_id"] == unknown.to_string())
        .unwrap();
    assert_eq!(row["media_kind"], "text");
    assert_eq!(row["sha256"], sha256(unknown_text.as_bytes()));
    let invalid_row = exact["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["object_id"] == invalid.to_string())
        .unwrap();
    assert_eq!(invalid_row["status"], "invalid");
    let selected = json!([row["id"]]);
    let exact = h.command(owner, Method::Revise, &json!({"intake_id":exact["id"],
        "expected_revision":exact["revision"],"resolutions":[{"row_id":invalid_row["id"],"disposition":"skip"}]}))
        .await.unwrap();
    let lookup = json!({"intake_id":exact["id"]});
    assert_eq!(
        h.get(User::Peer, PROJECT, &lookup).await.unwrap_err(),
        "FORBIDDEN"
    );
    ArbitraryText {
        round: extra["id"].as_str().unwrap().into(),
        text: unknown_text,
        object: unknown,
        intake: exact,
        rows: selected,
    }
}

pub(super) async fn assert_no_inline_text(h: &Harness, input: &ArbitraryText) {
    for (family, id) in [
        ("media_intake_row", &input.rows[0]),
        ("media_intake_plan", &input.intake["plan_id"]),
    ] {
        let mut db = h.fixture.pool.acquire().await.unwrap();
        let record = checklist_store::media_authoring::get_record(
            &mut db,
            PROJECT,
            family,
            id.as_str().unwrap(),
        )
        .await
        .unwrap();
        if family == "media_intake_plan" {
            assert!(
                record.body["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row.get("text").is_none())
            );
        } else {
            assert!(record.body.get("text").is_none());
        }
    }
}

pub(super) async fn assert_publish_arbitrary_text(
    h: &Harness,
    transfers: &Transfers<'_>,
    garage: &GarageFixture,
    input: ArbitraryText,
) {
    let owner = User::Owner;
    let confirmed = h
        .command(owner, Method::Confirm, &commands::confirm(&input.intake))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&confirmed, input.rows),
        )
        .await
        .unwrap();
    assert_eq!(captured["state"], "captured");
    let preview = h.preview(owner, &input.round).await.unwrap();
    let retained = transfers
        .seed_retained_original(
            &garage.bucket(),
            garage.buckets.managed(),
            &preview["items"][0],
        )
        .await;
    let preview = h.preview(owner, &input.round).await.unwrap();
    let published = h
        .command(owner, Method::Publish, &commands::publication(&preview))
        .await
        .unwrap();
    let worker_view = h.worker_round(User::Worker, &input.round).await;
    assert_eq!(worker_view["state"], "open");
    transfers
        .assert_published_text(
            h,
            published["manifest_id"].as_str().unwrap(),
            input.object,
            input.text.as_bytes(),
            &retained,
        )
        .await;
}

pub(super) async fn preview_binary(
    h: &mut Harness,
    transfers: &Transfers<'_>,
    garage: &GarageFixture,
    verifier: &Arc<Maintenance>,
    text: &str,
) -> (String, Uuid, Value) {
    let owner = User::Owner;
    let binary = h.create_round("Binary and text in one exact take").await;
    let audio = transfers.upload(PROJECT, "Take 2.wav", WAV).await;
    let words = transfers
        .upload(PROJECT, "Take 10.txt", text.as_bytes())
        .await;
    let input = json!({"round_id":binary["id"],"sources":[
        {"object_id":words,"columns":{"group":"pair"}},
        {"object_id":audio,"columns":{"group":"pair"}}
    ]});
    let production_intake = h.intake.clone();
    h.intake = production_intake
        .clone()
        .with_test_file_verifier(Arc::new(GarageInspection {
            backend: verifier.clone(),
            bucket: garage.bucket(),
            bucket_name: garage.buckets.managed().into(),
        }));
    let binary_intake = h.command(owner, Method::Preview, &input).await.unwrap();
    h.intake = production_intake;
    assert_eq!(binary_intake["groups"].as_array().unwrap().len(), 1);
    assert_eq!(binary_intake["rows"][0]["name"], "Take 2.wav");
    assert_eq!(binary_intake["rows"][0]["media_kind"], "audio");
    (binary["id"].as_str().unwrap().into(), audio, binary_intake)
}

pub(super) async fn resume_combined_capture(h: &Harness, binary_intake: &Value) {
    let owner = User::Owner;
    let binary_intake = h
        .command(owner, Method::Confirm, &commands::confirm(binary_intake))
        .await
        .unwrap();
    let rows = binary_intake["row_ids"].as_array().unwrap();
    let partial = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&binary_intake, json!([rows[1]])),
        )
        .await
        .unwrap();
    let revised = h.command(owner,Method::Revise,&json!({"intake_id":partial["id"],"expected_revision":partial["revision"],
        "resolutions":[{"row_id":rows[0],"disposition":"include","title":"Revised uncaptured title"}]})).await.unwrap();
    let resumed = h
        .command(owner, Method::Confirm, &commands::confirm(&revised))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&resumed, json!([rows[0]])),
        )
        .await
        .unwrap();
    assert_eq!(
        captured["rows"][0]["item_id"],
        captured["rows"][1]["item_id"]
    );
    assert_eq!(
        captured["rows"][0]["candidate_id"],
        captured["rows"][1]["candidate_id"]
    );
}

pub(super) async fn assert_publish_relinks_audio(h: &Harness, round: &str, audio: Uuid) {
    let owner = User::Owner;
    let binary_preview = h.preview(owner, round).await.unwrap();
    let old_id = binary_preview["items"][0]["target_id"].as_str().unwrap();
    let binary_result = h
        .command(
            owner,
            Method::Publish,
            &commands::publication(&binary_preview),
        )
        .await
        .unwrap();
    assert_eq!(binary_result["state"], "open");
    let ownership: Vec<(String,bool)> = sqlx::query_as(
        "SELECT ref_id::text,active FROM checklist.object_references WHERE object_id=$1 AND ref_kind='media_item_target'",
    ).bind(audio).fetch_all(&h.fixture.pool).await.unwrap();
    assert_eq!(ownership.len(), 2);
    assert!(ownership.iter().any(|(id, active)| id == old_id && !active));
    let new_id = &ownership.iter().find(|(_, active)| *active).unwrap().0;
    let new_target: Value =
        sqlx::query_scalar("SELECT details FROM checklist.media_records WHERE id=$1")
            .bind(new_id)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    assert_eq!(new_target["published_from_target_id"], old_id);
}

pub(super) async fn assert_disappearing_object(h: &Harness, transfers: &Transfers<'_>, text: &str) {
    let owner = User::Owner;
    let changed = h.create_round("Unavailable after file preview").await;
    let known = transfers
        .upload(PROJECT, "Changed.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":changed["id"],"sources":[{"object_id":known}]});
    let intake = h.command(owner, Method::Preview, &args).await.unwrap();
    let intake = h
        .command(owner, Method::Confirm, &commands::confirm(&intake))
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.objects SET state='missing' WHERE id=$1")
        .bind(known)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let result = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&intake, intake["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "partial");
    assert_eq!(result["rows"][0]["capture_error"]["code"], "SOURCE_CHANGED");
}
