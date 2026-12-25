use super::{
    CONTEXT, DEFINITION, Harness, ITEM, MANIFEST, OTHER_PROJECT, PROJECT, ROUND, StatusCode,
    TARGET, TYPE, Value, json, media,
};
use checklist_store_media_decisions::build_manifest;

pub(crate) async fn manifest_and_authority() {
    let h = Harness::new().await;
    let kind = h
        .ok(
            "media_type_create",
            "owner",
            json!({"title":"Exact media","schema":{"schema_version":1,"name":"Exact media",
        "slots":[{"id":"text","kind":"text","required":true}]}}),
        )
        .await;
    let adopted=h.ok("media_type_adopt","owner",json!({"type_id":kind["id"],"expected_revision":1,
        "type_revision_id":kind["draft_revision_id"],"observed_type_token":kind["observed_type_token"]})).await;
    let round = h
        .ok(
            "media_round_create",
            "owner",
            json!({"type_id":kind["id"],"title":"Stored heads"}),
        )
        .await;
    let item = create_and_replay_item(&h, &round).await;
    let saved = store_manifest(&h, &round, &adopted, &item).await;
    let old = revise_draft_and_compare_published_target(&h, &round, &item, &saved).await;
    assert_published_evidence_immutable(&h, &saved, &old).await;
    let etag = assert_etag_scope(&h, &kind).await;
    assert_etag_write_preconditions(&h, &kind, &etag).await;
}

async fn create_and_replay_item(h: &Harness, round: &Value) -> Value {
    let input = json!({"round_id":round["id"],"title":"Exact body","candidates":[{"slots":[{"slot_id":"text","text":"first\r\n\u{0}é"}]}]});
    let request = h
        .writer("media_item_create", "owner", PROJECT, &input)
        .await;
    let once = request.try_clone().unwrap();
    let original = Harness::send(request).await;
    assert_eq!(original.0, StatusCode::OK);
    assert_eq!(original, Harness::send(once).await);
    let item = &original.1["data"];
    let read = |r: &Value, i: &Value| json!({"round_id":r["id"],"item_id":i["id"]});
    let exact = h.ok("media_item_get", "owner", read(round, item)).await;
    assert_eq!(
        exact["candidates"][0]["slots"][0]["text"],
        "first\r\n\u{0}é"
    );

    item.clone()
}

struct StoredManifest {
    id: String,
    body: Value,
    target: media::Record,
    definition: media::Record,
    context: media::Record,
    item: media::Record,
}

async fn store_manifest(
    h: &Harness,
    round: &Value,
    adopted: &Value,
    item: &Value,
) -> StoredManifest {
    let mut db = h.fixture.pool.begin().await.unwrap();
    let project = PROJECT;
    let mut rd = media::get_record(&mut db, project, ROUND, round["id"].as_str().unwrap())
        .await
        .unwrap();
    let d = media::get_record(
        &mut db,
        project,
        DEFINITION,
        adopted["adopted_revision_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let c = media::get_record(
        &mut db,
        project,
        CONTEXT,
        rd.body["context_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let i = media::get_record(&mut db, project, ITEM, item["id"].as_str().unwrap())
        .await
        .unwrap();
    let t = media::get_record(
        &mut db,
        project,
        TARGET,
        i.body["draft_target_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let body = verify_manifest_members(&rd, &d, &c, &i, &t);
    let (manifest_id, body) = record_published_manifest(&mut db, &mut rd, round, body).await;
    db.commit().await.unwrap();

    StoredManifest {
        id: manifest_id,
        body,
        target: t,
        definition: d,
        context: c,
        item: i,
    }
}

async fn record_published_manifest(
    db: &mut sqlx::PgConnection,
    rd: &mut media::Record,
    round: &Value,
    mut body: Value,
) -> (String, Value) {
    let manifest_id = uuid::Uuid::new_v4().to_string();
    body["id"] = json!(manifest_id);
    body["project_id"] = json!(PROJECT);
    body["revision"] = json!(1);
    body["origin"] = json!("agent");
    body["created_at"] = round["created_at"].clone();
    media::insert_record(
        db,
        &media::Record {
            family: MANIFEST,
            body: body.clone(),
        },
        None,
    )
    .await
    .unwrap();
    rd.body["manifest_id"] = json!(manifest_id);
    rd.body["state"] = json!("open");
    media::replace_head(db, rd).await.unwrap();
    (manifest_id, body)
}

fn verify_manifest_members(
    round: &media::Record,
    definition: &media::Record,
    context: &media::Record,
    item: &media::Record,
    target: &media::Record,
) -> Value {
    let body = build_manifest(round, definition, context, &[(item, target)]).unwrap();
    assert!(
        build_manifest(
            round,
            definition,
            context,
            &[(item, target), (item, target)]
        )
        .is_err()
    );
    let mut forged = target.clone();
    forged.body["context_id"] = json!("foreign-context");
    assert!(build_manifest(round, definition, context, &[(item, &forged)]).is_err());
    body
}

async fn revise_draft_and_compare_published_target(
    h: &Harness,
    round: &Value,
    item: &Value,
    saved: &StoredManifest,
) -> Value {
    let next = h
        .ok(
            "media_item_update",
            "owner",
            json!({"item_id":item["id"],"expected_revision":1,"title":"Next draft"}),
        )
        .await;
    assert_ne!(item["draft_target_id"], next["draft_target_id"]);
    assert_eq!(
        next["draft_target"]["review_basis_signature"],
        item["draft_target"]["review_basis_signature"]
    );
    let old = h
        .ok(
            "media_item_get",
            "owner",
            json!({"round_id":round["id"],"item_id":item["id"]}),
        )
        .await;
    assert_eq!(old["published"], true);
    assert_eq!(old["target"]["id"], saved.target.id());
    let worker = h
        .ok("media_round_get", "worker", json!({"round_id":round["id"]}))
        .await;
    assert_eq!(
        worker["manifest"],
        json!({"id":saved.id,"digest":saved.body["digest"]})
    );
    assert_eq!(worker["items"][0]["target_id"], saved.target.id());
    assert_eq!(
        worker["items"][0]["publication_preview"]["target_id"],
        next["draft_target_id"]
    );
    assert!(worker.get("context").is_none());

    old
}

async fn assert_published_evidence_immutable(h: &Harness, saved: &StoredManifest, old: &Value) {
    for evidence in [
        &saved.id,
        saved.target.id(),
        saved.definition.id(),
        saved.context.id(),
        old["candidates"][0]["id"].as_str().unwrap(),
    ] {
        let failed = sqlx::query(
            "UPDATE checklist.media_records SET revision=revision+1 WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(evidence)
        .execute(&h.fixture.pool)
        .await
        .unwrap_err();
        assert_eq!(failed.as_database_error().unwrap().code().unwrap(), "P0001");
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.events WHERE project_id=$1
        AND kind='media_item_create' AND entity_id=$2 AND owner_proof_id IS NOT NULL",
    )
    .bind(PROJECT)
    .bind(saved.item.id())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "replay writes one event");
}

async fn assert_etag_scope(h: &Harness, kind: &Value) -> String {
    let read_kind = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .send()
        .await
        .unwrap();
    let etag = read_kind.headers()["etag"].to_str().unwrap().to_owned();
    let other_issuer = h
        .reader(
            "media_type_get",
            "worker",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(other_issuer.status(), StatusCode::OK);
    assert_ne!(other_issuer.headers()["etag"], etag);
    let unchanged = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    let deny = h
        .reader(
            "media_type_get",
            "worker",
            OTHER_PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(deny.status(), StatusCode::FORBIDDEN);
    etag
}

async fn assert_etag_write_preconditions(h: &Harness, kind: &Value, etag: &str) {
    let guarded = h
        .writer(
            "media_type_revise",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"],"expected_revision":2,
        "if_match":etag,"title":"Same definition label"}),
        )
        .await;
    let (status, body) = Harness::send(guarded).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "signed exact ETag: {:?}",
        body["error"]
    );
    let updated = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", "*")
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    assert_ne!(updated.headers()["etag"], etag);
    let stale = h
        .writer(
            "media_type_revise",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"],"expected_revision":2,
        "if_match":etag,"title":"Stale label"}),
        )
        .await;
    assert_eq!(
        Harness::send(stale).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    let open = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND family=$2",
    )
    .bind(PROJECT)
    .bind(TYPE)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(open, 1);
}
