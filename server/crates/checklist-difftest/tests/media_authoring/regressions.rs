use super::*;
use axum::http::header;
use checklist_api::base::limits::MAX_REQUEST_TARGET;
use checklist_store_admission::queues::WorkerLane;
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use uuid::Uuid;

async fn create_type(h: &Harness) -> Value {
    h.ok(
        "media_type_create",
        "owner",
        json!({"title":"Review type","schema":{"schema_version":1,"name":"Review type",
        "slots":[{"id":"text","kind":"text","required":true}]}}),
    )
    .await
}

fn adoption(kind: &Value) -> Value {
    json!({"type_id":kind["id"],"expected_revision":kind["revision"],
        "type_revision_id":kind["draft_revision_id"],
        "observed_type_token":kind["observed_type_token"]})
}

async fn new_round(h: &Harness, kind: &Value) -> Value {
    h.ok(
        "media_round_create",
        "owner",
        json!({"type_id":kind["id"],"title":"Authoring round"}),
    )
    .await
}

async fn adopted_type(h: &Harness) -> Value {
    let kind = create_type(h).await;
    h.ok("media_type_adopt", "owner", adoption(&kind)).await
}

async fn round_with_two_items(h: &Harness) -> Value {
    let round = new_round(h, &adopted_type(h).await).await;
    for title in ["First item", "Second item"] {
        h.ok(
            "media_item_create",
            "owner",
            json!({"round_id":round["id"],"title":title}),
        )
        .await;
    }
    round
}

#[checklist_test_pg::pg_test]
async fn read_only_media_pages_preserve_existing_cursors_and_storage() {
    let h = Harness::new().await;
    let round = round_with_two_items(&h).await;
    let args = json!({"round_id":round["id"],"limit":1});
    let worker = h.ok("media_round_get", "worker", args.clone()).await;
    let owner = h.ok("media_item_page", "owner", args.clone()).await;
    for (method, role, page) in [
        ("media_round_get", "worker", &worker),
        ("media_item_page", "owner", &owner),
    ] {
        assert!(page["next_cursor"].is_string(), "{method} {role}");
    }
    h.ok("media_round_get", "peer", args.clone()).await;
    let pool = &h.fixture.pool;
    sqlx::query(
        "UPDATE checklist.query_snapshots SET expires_at=statement_timestamp()
         WHERE id=(SELECT id FROM checklist.query_snapshots ORDER BY expires_at DESC LIMIT 1)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.installation SET admission_mode='read_only'")
        .execute(pool)
        .await
        .unwrap();
    let inventory = || async {
        let snapshots = sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT id,payload_id FROM checklist.query_snapshots ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let payloads =
            sqlx::query_scalar::<_, Uuid>("SELECT id FROM checklist.payloads ORDER BY id")
                .fetch_all(pool)
                .await
                .unwrap();
        (snapshots, payloads)
    };
    let before = inventory().await;
    assert_eq!(before.0.len(), 3);
    for (method, role, field, original) in [
        ("media_round_get", "worker", "items", worker),
        ("media_item_page", "owner", "rows", owner),
    ] {
        let first = h.ok(method, role, args.clone()).await;
        assert_eq!(inventory().await, before, "{method} changed storage");
        assert_eq!(first[field], original[field]);
        assert_eq!(first["total"], 2);
        assert_eq!(first["has_more"], true);
        assert_eq!(first["next_cursor"], Value::Null);

        let mut continuation = args.clone();
        continuation["cursor"] = original["next_cursor"].clone();
        let next = h.ok(method, role, continuation).await;
        assert_eq!(next[field].as_array().unwrap().len(), 1);
        assert_ne!(next[field][0]["id"], first[field][0]["id"]);
        assert_eq!(next["has_more"], false);
    }
    assert_eq!(inventory().await, before);
}

#[checklist_test_pg::pg_test]
async fn overlapping_snapshot_cleanup_allows_both_first_pages() {
    let h = Harness::new().await;
    let round = round_with_two_items(&h).await;
    let args = json!({"round_id":round["id"],"limit":1});
    h.ok("media_round_get", "worker", args.clone()).await;
    let pool = &h.fixture.pool;
    let expired: Uuid = sqlx::query_scalar(
        "UPDATE checklist.query_snapshots SET expires_at=statement_timestamp() RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let mut cleanup = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.query_snapshots IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *cleanup)
        .await
        .unwrap();
    let release = async {
        // Ensure both requests reach the snapshot table before cleanup commits.
        wait_for_snapshot_requests(pool).await;
        sqlx::query(
            "WITH expired AS (DELETE FROM checklist.query_snapshots WHERE id=$1 RETURNING payload_id)
             DELETE FROM checklist.payloads WHERE id IN (SELECT payload_id FROM expired)",
        )
        .bind(expired)
        .execute(&mut *cleanup)
        .await
        .unwrap();
        cleanup.commit().await.unwrap();
    };
    let (worker, owner, ()) = tokio::join!(
        Harness::send(h.reader("media_round_get", "worker", PROJECT, &args)),
        Harness::send(h.reader("media_item_page", "owner", PROJECT, &args)),
        release,
    );
    for (status, page) in [worker, owner] {
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["data"]["total"], 2);
        assert!(page["data"]["next_cursor"].is_string());
    }
    let snapshots: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.query_snapshots")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(snapshots, 2);
}

async fn wait_for_snapshot_requests(pool: &sqlx::PgPool) {
    tokio::time::timeout(Duration::from_millis(400), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(DISTINCT pid) FROM pg_locks
                 WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database())
                 AND relation='checklist.query_snapshots'::regclass AND NOT granted",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("both requests must reach the snapshot table");
}

#[checklist_test_pg::pg_test]
async fn item_cursors_fit_https_and_freeze_100_and_101_items() {
    let h = Harness::new().await;
    let round = new_round(&h, &adopted_type(&h).await).await;
    let mut items = Vec::new();
    let mut expired_payload = None;
    for size in [100, 101] {
        while items.len() < size {
            items.push(
                h.ok(
                    "media_item_create",
                    "owner",
                    json!({"round_id":round["id"],"title":format!("Item {}",items.len())}),
                )
                .await,
            );
        }
        items.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
        let args = json!({"round_id":round["id"],"limit":1});
        let page = h.ok("media_round_get", "worker", args.clone()).await;
        assert_eq!(page["counts"], json!({"pending":size}));
        assert_eq!(page["items"][0]["id"], items[0]["id"]);
        let unseen = items.last().unwrap();
        let edited = h
            .ok(
                "media_item_update",
                "owner",
                json!({"item_id":unseen["id"],"title":format!("New title {size}"),
            "expected_revision":unseen["revision"]}),
            )
            .await;
        assert_ne!(unseen["draft_target_id"], edited["draft_target_id"]);

        assert_frozen_cursor(&h, &round, &page, &items, size).await;
        if let Some(payload) = expired_payload {
            let still_exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT FROM checklist.payloads WHERE id=$1)")
                    .bind(payload)
                    .fetch_one(&h.fixture.pool)
                    .await
                    .unwrap();
            assert!(!still_exists);
        }
        expired_payload = Some(
            sqlx::query_scalar::<_, Uuid>(
                "UPDATE checklist.query_snapshots SET expires_at=statement_timestamp()
             RETURNING payload_id",
            )
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap(),
        );
        let (status, refused) = Harness::send(h.reader(
            "media_round_get",
            "worker",
            PROJECT,
            &cursor_args(&round, &page, 100),
        ))
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(refused["error"]["code"], "CURSOR_RESET");
        *items.last_mut().unwrap() = edited;
    }
}

fn cursor_args(round: &Value, page: &Value, limit: u32) -> Value {
    json!({"round_id":round["id"],"limit":limit,"cursor":page["next_cursor"]})
}

async fn assert_frozen_cursor(
    h: &Harness,
    round: &Value,
    page: &Value,
    items: &[Value],
    size: usize,
) {
    let request = |role, args: &Value| h.reader("media_round_get", role, PROJECT, args);
    let wire = request("worker", &cursor_args(round, page, 1))
        .build()
        .unwrap();
    let target_bytes = wire.url().path().len() + 1 + wire.url().query().unwrap().len();
    assert!(
        target_bytes <= MAX_REQUEST_TARGET,
        "size {size}: {target_bytes} bytes"
    );
    let (status, next) = Harness::send(request("worker", &cursor_args(round, page, 100))).await;
    assert_eq!(status, StatusCode::OK, "size {size}: {next}");
    let data = &next["data"];
    assert_eq!(data["total"], size);
    assert_eq!(data["counts"], page["counts"]);
    assert_eq!(data["has_more"], false);
    let actual = data["items"].as_array().unwrap();
    assert_eq!(actual.len(), size - 1);
    assert_snapshot_items(actual, &items[1..]);
    let (status, refused) = Harness::send(request("peer", &cursor_args(round, page, 100))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused["error"]["code"], "CURSOR_RESET");
}

fn assert_snapshot_items(actual: &[Value], originals: &[Value]) {
    for (seen, original) in actual.iter().zip(originals) {
        assert_eq!(seen["id"], original["id"]);
        assert_eq!(seen["target_id"], original["draft_target_id"]);
        assert_eq!(seen["revision"], original["revision"]);
        assert_eq!(seen["title"], original["title"]);
    }
}

#[checklist_test_pg::pg_test]
async fn documented_media_query_encoding() {
    let h = Harness::new().await;
    let round = new_round(&h, &adopted_type(&h).await).await;
    h.ok(
        "media_item_create",
        "owner",
        json!({"round_id":round["id"],"title":"Matching item"}),
    )
    .await;
    let rounds = "media_round_list";
    let (status, list) = Harness::send(raw_query(
        &h,
        rounds,
        "worker",
        &[("state", "draft"), ("state", "open")],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["data"]["rounds"][0]["id"], round["id"]);
    for invalid in [
        vec![("state", r#"["draft","open"]"#)],
        vec![("limit", "1"), ("limit", "2")],
    ] {
        assert_eq!(
            Harness::send(raw_query(&h, rounds, "worker", &invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_query_filter_encoding(&h, &round).await;
}

fn raw_query(
    h: &Harness,
    method: &str,
    role: &str,
    fields: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    let mut url = reqwest::Url::parse(&format!("{}/v1/queries/{method}", h.base)).unwrap();
    url.query_pairs_mut()
        .append_pair("project_id", PROJECT)
        .extend_pairs(fields.iter().copied());
    h.client
        .get(url)
        .bearer_auth(&h.access(role).0.access_token)
}

async fn assert_query_filter_encoding(h: &Harness, round: &Value) {
    let items = "media_item_counts";
    let round_id = round["id"].as_str().unwrap();
    let raw = r#"{"dispositions":["pending"]}"#;
    let encoded = encode_secret(raw.as_bytes());
    let (status, count) = Harness::send(raw_query(
        h,
        items,
        "owner",
        &[("round_id", round_id), ("filter", &encoded)],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{count}");
    assert_eq!(count["data"]["counts"], json!({"pending":1}));
    for invalid in [
        raw.to_owned(),
        format!("{encoded}="),
        encode_secret(br#"{ "dispositions":["pending"]}"#),
        encode_secret(br#"{"dispositions":["pending"],"dispositions":["pending"]}"#),
        encode_secret(&[0xff]),
    ] {
        assert_eq!(
            Harness::send(raw_query(
                h,
                items,
                "owner",
                &[("round_id", round_id), ("filter", &invalid)]
            ))
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[checklist_test_pg::pg_test]
async fn signed_item_commands_accept_exact_limit_and_reject_one_byte_over() {
    let h = Harness::new().await;
    let round = new_round(&h, &adopted_type(&h).await).await;
    let max = 262_144;
    let ascii = "a".repeat(max);
    let escaped = "\u{0}".repeat(max);
    let candidates = |text: &str| json!([{"slots":[{"slot_id":"text","text":text}]}]);
    let item = h
        .ok(
            "media_item_create",
            "owner",
            json!({"round_id":round["id"],"title":"Exact ASCII","candidates":candidates(&ascii)}),
        )
        .await;
    let updated = h
        .ok(
            "media_item_update",
            "owner",
            json!({"item_id":item["id"],"expected_revision":item["revision"],
            "candidates":candidates(&escaped)}),
        )
        .await;
    let mut db = h.fixture.pool.acquire().await.unwrap();
    for (item, text) in [(&item, &ascii), (&updated, &escaped)] {
        let id = item["draft_target"]["candidate_ids"][0].as_str().unwrap();
        let candidate = media::get_record(&mut db, PROJECT, CANDIDATE, id)
            .await
            .unwrap();
        assert_eq!(
            candidate.body["slots"][0]["text"].as_str(),
            Some(text.as_str())
        );
        assert_eq!(
            candidate.body["slots"][0]["sha256"],
            checklist_domain::media_authoring::sha256(text.as_bytes())
        );
    }
    let oversized = format!("{escaped}x");
    for (method, args) in [
        (
            "media_item_create",
            json!({"round_id":round["id"],"title":"Over limit",
            "candidates":candidates(&oversized)}),
        ),
        (
            "media_item_update",
            json!({"item_id":item["id"],"expected_revision":updated["revision"],
            "candidates":candidates(&oversized)}),
        ),
    ] {
        let (status, rejected) =
            Harness::send(h.writer(method, "owner", PROJECT, &args).await).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(rejected["error"]["code"], "INVALID_INPUT");
        assert_eq!(rejected["command_outcome"], "rejected");
    }
}

#[checklist_test_pg::pg_test]
async fn missing_or_invalid_admission_keeps_original_id_and_unknown_outcome() {
    let h = Harness::new().await;
    for proof in [None, Some("invalid")] {
        let mut request = h
            .writer(
                "media_type_create",
                "owner",
                PROJECT,
                &json!({"title":"No admission"}),
            )
            .await
            .build()
            .unwrap();
        let id = request.headers()["checklist-command-id"]
            .to_str()
            .unwrap()
            .to_owned();
        request.headers_mut().remove("checklist-command-admission");
        if let Some(proof) = proof {
            request.headers_mut().insert(
                "checklist-command-admission",
                header::HeaderValue::from_static(proof),
            );
        }
        let (status, response) = Harness::decode(h.client.execute(request).await.unwrap()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{response}");
        assert_eq!(response["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
        assert_eq!(response["command_id"], id);
        assert_eq!(response["command_outcome"], "unknown");
        assert!(matches!(
            h.fixture
                .service
                .owner_receipt(&h.fixture.owner.access_token, Some(PROJECT), &id)
                .await,
            Err(checklist_store_core::Error::NotFound)
        ));
    }
}

#[checklist_test_pg::pg_test]
async fn a_failed_post_commit_payload_read_is_recoverable_from_the_receipt() {
    let h = Harness::new().await;
    // Make the shared payload parts unavailable at commit in this disposable DB.
    // The same handle can still recover metadata for the committed command.
    sqlx::raw_sql("CREATE FUNCTION checklist.fixture_pause_parts() RETURNS trigger
        LANGUAGE plpgsql AS $$ BEGIN
           ALTER TABLE checklist.payload_parts RENAME TO fixture_paused_parts;
           RETURN NULL;
        END $$;
        CREATE CONSTRAINT TRIGGER fixture_pause_parts AFTER UPDATE ON checklist.commands
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
           WHEN (NEW.method='media_type_create' AND NEW.state='succeeded' AND NEW.payload_id IS NOT NULL)
           EXECUTE FUNCTION checklist.fixture_pause_parts()")
        .execute(&h.fixture.pool).await.unwrap();
    let args = json!({"title":"Payload-backed receipt","rubric":"Exact text with NUL \u{0}."});
    let request = h.writer("media_type_create", "owner", PROJECT, &args).await;
    let replay = request.try_clone().unwrap();
    let wire = replay.try_clone().unwrap().build().unwrap();
    let id = wire.headers()["checklist-command-id"].to_str().unwrap();
    let (status, fault) = Harness::send(request).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{fault}");
    assert_eq!(fault["error"]["code"], "STORE_UNAVAILABLE");
    assert_eq!(fault["command_outcome"], "unknown");
    assert_eq!(fault["command_id"], id);

    let canonical = h
        .fixture
        .service
        .owner_receipt(&h.fixture.owner.access_token, Some(PROJECT), id)
        .await
        .unwrap();
    assert_eq!(canonical.command_id, id);
    assert!(matches!(
        canonical.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(_)))
    ));
    sqlx::query("ALTER TABLE checklist.fixture_paused_parts RENAME TO payload_parts")
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let (status, recovered) = Harness::send(replay).await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["command_id"], id);
    assert_eq!(recovered["command_outcome"], "succeeded");
    assert_eq!(
        recovered["data"]["draft_revision"]["rubric"],
        args["rubric"]
    );
}

impl Harness {
    pub(super) async fn run_operation(&self, location: &str) {
        let leases = self
            .fixture
            .store
            .claim_jobs(
                &WorkerLane {
                    kind: "operation",
                    machine_id: None,
                    owner: Uuid::new_v4(),
                },
                1,
            )
            .await
            .unwrap();
        let [lease] = leases.as_slice() else {
            panic!("expected one operation job")
        };
        assert_eq!(location, format!("/v1/operations/{}", lease.target_id));
        checklist_store_runtime::base::fixture::run_project_operation(&self.fixture.service, lease)
            .await
            .unwrap();
    }

    pub(super) fn operation(&self, location: &str, role: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{location}", self.base))
            .bearer_auth(&self.access(role).0.access_token)
    }
}

#[checklist_test_pg::pg_test]
async fn adoption_and_retirement_admit_durable_operations_and_replay_original() {
    let h = Harness::new().await;
    let kind = create_type(&h).await;
    let mut revision = 1;
    for (method, args, state) in [
        ("media_type_adopt", adoption(&kind), "adopted"),
        (
            "media_type_retire",
            json!({"type_id":kind["id"],"expected_revision":2}),
            "retired",
        ),
    ] {
        let request = h.writer(method, "owner", PROJECT, &args).await;
        let response = request.try_clone().unwrap().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let location = response.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        let accepted: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(accepted["command_outcome"], "accepted");
        assert_eq!(
            location,
            format!(
                "/v1/operations/{}",
                accepted["operation_id"].as_str().unwrap()
            )
        );
        assert_eq!(accepted["data"]["state"], "queued");
        assert_eq!(
            Harness::send(h.operation(&location, "owner")).await,
            (StatusCode::OK, accepted.clone())
        );
        assert_eq!(
            Harness::send(request.try_clone().unwrap()).await,
            (StatusCode::ACCEPTED, accepted.clone())
        );
        assert_eq!(
            h.ok("media_type_get", "owner", json!({"type_id":kind["id"]}))
                .await["revision"],
            revision
        );
        assert_eq!(
            Harness::send(h.operation(&location, "peer")).await.0,
            StatusCode::NOT_FOUND
        );
        h.run_operation(&location).await;
        revision += 1;
        let (status, terminal) = Harness::send(h.operation(&location, "owner")).await;
        assert_eq!(status, StatusCode::OK, "{terminal}");
        assert_eq!(terminal["command_id"], accepted["command_id"]);
        assert_eq!(terminal["operation_id"], accepted["operation_id"]);
        assert_eq!(terminal["command_outcome"], "succeeded");
        assert_eq!(terminal["data"]["state"], state);
        assert_eq!(terminal["data"]["revision"], revision);
        assert_eq!(Harness::send(request).await, (StatusCode::OK, terminal));
    }
}

#[checklist_test_pg::pg_test]
async fn applying_a_queued_adoption_rechecks_the_type_head() {
    let h = Harness::new().await;
    let kind = create_type(&h).await;
    let response = h
        .writer("media_type_adopt", "owner", PROJECT, &adoption(&kind))
        .await
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let location = response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let (_, accepted) = Harness::decode(response).await;
    let revised = h
        .ok(
            "media_type_revise",
            "owner",
            json!({
                "type_id":kind["id"],"expected_revision":1,"rubric":"Fresh revision"
            }),
        )
        .await;
    h.run_operation(&location).await;
    let (status, rejected) = Harness::send(h.operation(&location, "owner")).await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(rejected["error"]["code"], "REVISION_CONFLICT");
    assert_eq!(rejected["command_id"], accepted["command_id"]);
    assert_eq!(rejected["command_outcome"], "rejected");
    let current = h
        .ok("media_type_get", "owner", json!({"type_id":kind["id"]}))
        .await;
    assert_eq!(current["draft_revision_id"], revised["draft_revision_id"]);
    assert_eq!(current["state"], "draft");
}
