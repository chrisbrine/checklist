use super::*;

pub(crate) async fn scope_and_cached_validator() {
    let case = Case::new().await;
    let auth = case.owner();
    let facts = Facts {
        target: None,
        progress: None,
    };
    assert_validator_scope(&case, &auth, &facts).await;
    let inactive = health_get(&case.db.store, &auth, &facts, PROJECT, OTHER)
        .await
        .unwrap();
    let mut old_tag = HeaderMap::new();
    old_tag.insert(
        "if-none-match",
        HeaderValue::from_str(&inactive.etag).unwrap(),
    );
    let ready = case.event_page(&auth, Start::Now).await;
    let old = case.db.store.identity();
    let (store, auth) = advance_validator_incarnation(&case, auth, old).await;
    assert_old_validator_refused(&case, &store, &auth, &facts, &ready.cursor).await;
    let fresh_auth = reauthenticate_owner(&case, auth).await;
    let current = health_get(&store, &fresh_auth, &facts, PROJECT, OTHER)
        .await
        .unwrap();
    assert_eq!(current.data, inactive.data);
    assert_eq!(health_response(current, &old_tag).status(), StatusCode::OK);
    assert_eq!(
        code(
            store
                .activity_events(&fresh_auth, &case.key, Start::Resume(&ready.cursor))
                .await
        ),
        "CURSOR_RESET"
    );
    assert_old_primary_unproved(&case.db.pool, old).await;
}

async fn assert_old_primary_unproved(pool: &PgPool, old: Identity) {
    assert!(matches!(
        Store::initialize(pool, old, InitialMode::Writable).await,
        Err(Error::ContinuityUnproved)
    ));
}

async fn assert_old_validator_refused(
    case: &Case,
    store: &Store,
    auth: &Authority,
    facts: &Facts,
    cursor: &str,
) {
    // Token-family incarnation prevents the old issuer from reusing its validator.
    assert_eq!(
        read_code(health_get(store, auth, facts, PROJECT, TICKET).await),
        "FORBIDDEN"
    );
    assert_eq!(
        code(
            store
                .activity_events(auth, &case.key, Start::Resume(cursor))
                .await
        ),
        "FORBIDDEN"
    );
}

async fn advance_validator_incarnation(
    case: &Case,
    auth: Authority,
    old: Identity,
) -> (Arc<Store>, Authority) {
    let advanced = Identity {
        incarnation: Uuid::new_v4(),
        ..old
    };
    sqlx::query("UPDATE checklist.installation SET incarnation=$1")
        .bind(advanced.incarnation)
        .execute(&case.db.pool)
        .await
        .unwrap();
    let store = Arc::new(Store::for_verified_primary(
        case.db.pool.clone(),
        advanced,
        checklist_store_admission::proof::AdmissionKey::new(&[53; 32]),
    ));
    let (service, _) = crate::identity_fixture::service(&case.db.pool, advanced);
    let auth = Authority {
        identity: Arc::new(service),
        ..auth
    };
    (store, auth)
}

async fn assert_validator_scope(case: &Case, auth: &Authority, facts: &Facts) {
    let old = health_get(&case.db.store, auth, facts, PROJECT, TICKET)
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    let tag = old.etag.clone();
    headers.insert("if-none-match", HeaderValue::from_str(&tag).unwrap());
    assert_eq!(
        health_response(old, &headers).status(),
        StatusCode::NOT_MODIFIED
    );
    // A different authorized representation can reuse the same decimal revision.
    let other = health_get(&case.db.store, auth, facts, PROJECT, OTHER)
        .await
        .unwrap();
    assert_eq!(health_response(other, &headers).status(), StatusCode::OK);
}

async fn reauthenticate_owner(case: &Case, auth: Authority) -> Authority {
    let issuer = &case.db.owner.issuer_id;
    let mut envelope = auth
        .identity
        .reauth_challenge(issuer)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let fresh = auth
        .identity
        .finish_reauth(checklist_store_identity::ReauthenticateFinish {
            issuer_id: issuer.to_owned(),
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: case.db.owner_key.sign(&envelope),
        })
        .await
        .unwrap();
    Authority {
        access: fresh.access_token,
        ..auth
    }
}

pub(crate) async fn exact_history_hydration() {
    let case = Case::new().await;
    let auth = case.owner();
    sqlx::query("INSERT INTO checklist.messages
        (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
        VALUES($1,'match',1,$2,'system','system','system','note','all','matching note',$4),
              ($1,'different',1,$3,'system','system','system','note','all','unrelated note',$4)")
        .bind(PROJECT).bind(TICKET).bind(OTHER).bind(FEB).execute(&case.db.pool).await.unwrap();
    append(
        &case.db.pool,
        [Draft {
            data: json!({"message_id":"match","reply_id":"different"}),
            ..Draft::ticket("message_saved", FEB)
        }],
    )
    .await;
    let history = case.history(&auth, TICKET, None, None).await.unwrap();
    assert_eq!(history.messages.len(), 1);
    assert!(history.messages[0].get().contains("matching note"));
    assert!(!history.messages[0].get().contains("unrelated note"));
}

const RICH: &str = r#"{"schema_version":1, "blocks":[{"type":"markdown","fallback":"Correction 1","block_id":"revision"}]}"#;

pub(crate) async fn history_revisions(retract: bool) -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let digest = checklist_domain::identity::Digest::hash(
        br#"{"content":{"blocks":[{"block_id":"revision","fallback":"Correction 1","type":"markdown"}],"schema_version":1},"text":"Correction 1"}"#,
    );
    seed_original_note(&case).await;
    seed_note_revisions(&case, retract, digest).await;
    let page = case.history(&auth, TICKET, None, Some(1)).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    let original: Value = serde_json::from_str(page.messages[0].get()).unwrap();
    assert_eq!(original["body"], "Original note");
    let revisions = original["note_revisions"]
        .as_array()
        .expect("linked revisions on the original page");
    assert!(
        revisions
            .iter()
            .all(|item| item["correction_of"] == original["id"])
    );

    let correction = check_correction_page(&case, &auth, &page, &original, digest, retract).await;
    json!({
        "state":original["note_revision_state"],"count":original["note_revision_count"],
        "truncated":original["note_revisions_truncated"],"has_more":page.has_more,
        "revision_text":revisions.iter().map(|item| &item["body"]).collect::<Vec<_>>(),
        "correction_state":correction["note_revision_state"],
        "content":correction["content"], "content_schema_version":correction["content_schema_version"],
        "content_digest":correction["content_digest"]
    })
}

async fn check_correction_page(
    case: &Case,
    auth: &Authority,
    page: &History,
    original: &Value,
    digest: checklist_domain::identity::Digest,
    retract: bool,
) -> Value {
    let next = case
        .history(auth, TICKET, Some(&page.next_cursor), Some(1))
        .await
        .unwrap();
    assert_eq!(next.messages.len(), 1);
    let correction: Value = serde_json::from_str(next.messages[0].get()).unwrap();
    assert_eq!(correction["correction_of"], original["id"]);
    assert_eq!(correction["note_revision_count"], 0);
    assert_eq!(correction["note_revisions"], json!([]));
    assert_eq!(correction["note_revisions_truncated"], false);
    assert_eq!(correction["content_digest"], json!(digest));
    assert!(next.messages[0].get().contains(RICH));
    if !retract {
        let revisions = original["note_revisions"].as_array().unwrap();
        let raw: std::collections::BTreeMap<String, &RawValue> =
            serde_json::from_str(page.messages[0].get()).unwrap();
        assert!(raw["note_revisions"].get().contains(RICH));
        assert_eq!(revisions[0]["content_digest"], correction["content_digest"]);
        assert_eq!(
            revisions[0]["content_schema_version"],
            correction["content_schema_version"]
        );
    }
    correction
}

async fn seed_original_note(case: &Case) {
    sqlx::query(
        "INSERT INTO checklist.messages
        (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
        VALUES($1,'original',1,$2,'system','system','system','note','all','Original note',$4),
              ($1,'foreign-note',1,$3,'system','system','system','note','all','Unrelated note',$4)",
    )
    .bind(PROJECT).bind(TICKET).bind(OTHER).bind(FEB)
    .execute(&case.db.pool).await.unwrap();
    let original = Draft {
        data: json!({"message_id":"original","reply_id":"foreign-note"}),
        ..Draft::ticket("message_saved", FEB)
    };
    append(&case.db.pool, [original]).await;
}

async fn seed_note_revisions(
    case: &Case,
    retract: bool,
    digest: checklist_domain::identity::Digest,
) {
    let total = if retract { 12 } else { 1 };
    for n in 1..=total {
        let message = format!("revision-{n}");
        let (kind, body) = if retract && n == 2 {
            ("retraction", "Withdrawn".into())
        } else {
            ("correction", format!("Correction {n}"))
        };
        let mut details = json!({"correction_of":"original"});
        if n == 1 {
            details["content_schema_version"] = json!(1);
            details["content_digest"] = json!(digest);
        }
        // Backdated timestamps prove that the cap and nested order use storage order.
        let timestamp = FEB + Duration::seconds(13 - n);
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at,details,content_source)
             VALUES($1,$2,1,$3,'system','system','system',$4,'all',$5,$6,$7,$8)",
        )
        .bind(PROJECT).bind(&message).bind(TICKET).bind(kind).bind(body).bind(timestamp)
        .bind(details).bind((n == 1).then_some(RICH)).execute(&case.db.pool).await.unwrap();
        append(
            &case.db.pool,
            [Draft {
                data: json!({"message_id":message}),
                ..Draft::ticket("message_saved", timestamp)
            }],
        )
        .await;
    }
    // Reject a stale or malformed cross-subject link as well as the event reference.
    sqlx::query(
        "UPDATE checklist.messages SET details=$2,kind='correction'
         WHERE project_id=$1 AND id='foreign-note'",
    )
    .bind(PROJECT)
    .bind(json!({"correction_of":"original"}))
    .execute(&case.db.pool)
    .await
    .unwrap();
}

pub(crate) async fn history_large_revisions() -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let original = case
        .send_owner_note(json!({"task_id":TICKET,"body":"Original note"}))
        .await;
    let bodies: Vec<_> = ('a'..='e')
        .map(|letter| letter.to_string().repeat(60_000))
        .collect();
    let mut corrections = Vec::new();
    for body in &bodies {
        let id = case
            .send_owner_note(
                json!({"task_id":TICKET,"kind":"correction","correction_of":original,"body":body}),
            )
            .await;
        corrections.push(id);
    }

    let page = large_revision_page(&case, &auth).await;
    let note = assert_large_revision_bodies(&page, &original, &bodies, &corrections);
    let revisions = note["note_revisions"].as_array().unwrap();
    let next = case
        .history(&auth, TICKET, Some(&page.next_cursor), Some(1))
        .await
        .unwrap();
    assert_eq!(next.events.len(), 1);
    assert_eq!(next.messages.len(), 1);
    let correction: Value = serde_json::from_str(next.messages[0].get()).unwrap();
    assert_eq!(correction["id"], corrections[0]);
    assert_eq!(correction["body"], bodies[0]);
    json!({
        "state":note["note_revision_state"], "count":note["note_revision_count"],
        "truncated":note["note_revisions_truncated"], "has_more":page.has_more,
        "revision_lengths":revisions.iter().map(|revision| revision["body"].as_str().unwrap().len()).collect::<Vec<_>>(),
        "next_is_first_correction":next.events[0]["data"]["message_id"] == correction["id"],
    })
}

fn assert_large_revision_bodies(
    page: &History,
    original: &str,
    bodies: &[String],
    corrections: &[String],
) -> Value {
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0]["data"]["message_id"], original);
    assert_eq!(page.messages.len(), 1);
    let note: Value = serde_json::from_str(page.messages[0].get()).unwrap();
    assert_eq!(note["id"], original);
    assert_eq!(note["body"], "Original note");
    let revisions = note["note_revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), bodies.len());
    for ((revision, body), id) in revisions.iter().zip(bodies).zip(corrections) {
        assert_eq!(revision["id"], *id);
        assert_eq!(revision["correction_of"], original);
        assert_eq!(revision["body"], *body);
    }
    note
}

async fn large_revision_page(case: &Case, auth: &Authority) -> History {
    let query = || HistoryQuery {
        project: PROJECT,
        subject: HistorySubject::Task(TICKET),
        after: None,
        limit: Some(1),
    };
    assert_small_budget_refusal(case, auth, query()).await;
    let budget = Arc::new(Semaphore::new(TRANSIENT_BYTES));
    let response = case.history_response(auth, query(), &budget).await.unwrap();
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES - 2 * PART_BYTES);
    let mut body = response.into_body().into_data_stream();
    let first = body.next().await.unwrap().unwrap();
    let second = body.next().await.unwrap().unwrap();
    assert_eq!(first.len(), PART_BYTES);
    assert!((1..=PART_BYTES).contains(&second.len()));
    assert!(body.next().await.is_none());
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES - 2 * PART_BYTES);
    let mut wire = first.to_vec();
    wire.extend_from_slice(&second);
    drop((first, second));
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES);

    History::decode(&wire)
}

async fn assert_small_budget_refusal(case: &Case, auth: &Authority, query: HistoryQuery<'_>) {
    let small = Arc::new(Semaphore::new(2 * MIB + PART_BYTES));
    assert_eq!(
        read_code(case.history_response(auth, query, &small).await),
        "PROJECTION_BUSY"
    );
    assert_eq!(small.available_permits(), 2 * MIB + PART_BYTES);
}
