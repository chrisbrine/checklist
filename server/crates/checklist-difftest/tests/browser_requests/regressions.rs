use super::*;

async fn update(f: &Fixture, sql: &'static str) {
    sqlx::raw_sql(sql).execute(&f.pool).await.unwrap();
}

#[tokio::test]
async fn review_attachment_has_its_own_digest() {
    let m = review_fixture().await;
    let f = &m.f;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    let expected =
        json!({"manifest_id":"manifest","attachment_id":"image","sha256":"ab".repeat(32)});
    let old = p.get("").send().await.unwrap();
    let current = p.data("?more=1").await;
    let item = &current["item"];
    assert_eq!(old.status(), 200, "extended target {}", item["target"]);
    assert_eq!(
        serde_json::from_str::<Value>(&old.text().await.unwrap()).unwrap()["data"]["item"]["target"],
        expected
    );
    assert_eq!(item["target"], expected);
    assert_eq!(item["protected"], true);
    assert_eq!(item["summary"]["purpose"], "review");
    assert_eq!(item["actions"], json!([]));
    update(
        f,
        "UPDATE checklist.tickets SET current_manifest_id=NULL WHERE id='ticket-cache-1'",
    )
    .await;
    unavailable(&p, "no longer current").await;
    update(
        f,
        "UPDATE checklist.tickets SET current_manifest_id='manifest' WHERE id='ticket-cache-1';
        UPDATE checklist.manifests SET digest=decode(repeat('cd',32),'hex') WHERE id='manifest'",
    )
    .await;
    unavailable(&p, "changed manifest").await;
}

#[tokio::test]
async fn search_with_null_text_options() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let f = &m.f;
    update(f,r#"UPDATE checklist.human_requests SET form=jsonb_set(form,'{questions,1,options}','null') WHERE id='r';
        UPDATE checklist.request_responses SET payload=jsonb_set(payload,'{answers}','[{"question_id":"t1","text":"ochre"}]')"#).await;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    let path = "/v1/workspace?surface=requests&text=ochre";
    assert_eq!(p.data(path).await["rows"][0]["id"], "r");
    update(f,"UPDATE checklist.human_requests SET details=jsonb_set(details,'{form_history}','null');
        UPDATE checklist.request_responses SET form_revision=1 WHERE id='a1';
        UPDATE checklist.request_responses SET payload=jsonb_set(payload,'{answers}','{}') WHERE id='a2'").await;
    assert_eq!(p.data(path).await["open_count"], "1");
}

#[tokio::test]
async fn file_questions_keep_browser_actions() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 0).await;
    let f = &m.f;
    update(f,r#"UPDATE checklist.human_requests SET form=form||'{"file_requests":[{"id":"photo","prompt":"Photo","kind":"file"}]}'::jsonb WHERE id='r'"#).await;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    for action in ["snooze", "unsnooze"] {
        let detail = p.data("?more=1").await;
        assert_eq!(detail["item"]["protected"], false);
        assert_eq!(
            detail["item"]["actions"],
            json!([
                "answer",
                "partial",
                "clarification",
                "cannot_do",
                action,
                "cancel"
            ])
        );
        update(
            f,
            "UPDATE checklist.human_requests SET owner_snoozed=true WHERE id='r'",
        )
        .await;
    }
}

#[tokio::test]
async fn command_reason_is_public_and_directory_is_private() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let f = &m.f;
    update(f,r#"UPDATE checklist.human_requests SET form=jsonb_set(jsonb_set(form,'{command,reason}','"Match colour"'),
        '{questions,1}','{"id":"t1","type":"check","prompt":"Check","command":{"text":"inspect","working_directory":"hiddenmarker","reason":"Check shade"}}')
        WHERE id='r'"#).await;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    let item = &p.data("?more=1").await["item"];
    assert_eq!(item["command"]["reason"], "Match colour");
    assert_eq!(item["fields"][1]["command"]["reason"], "Check shade");
    assert_eq!(item["command"]["has_folder"], true);
    assert!(!item.to_string().contains("working_directory"));
}

#[tokio::test]
async fn media_validators_include_files_without_ticket_detail() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let f = &m.f;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    media_filters(f, &p).await;
    let mut scope = p.reader.set_scope(1);
    scope.projects[0].capabilities = vec![ProjectsRead, NeedsYouRead, EventsRead, MediaRead];
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    media_filters(f, &p).await;
}

async fn media_filters(f: &Fixture, p: &Page<'_>) {
    for suffix in ["", "&text=idle"] {
        let path = format!("/v1/workspace?surface=requests&owner_inbox_kind=media{suffix}");
        for (kind, id) in [
            ("object", "5373bda3-9137-4200-a2f6-bbfaaae44f31"),
            ("attachment", "image"),
        ] {
            let old = p.tag(&path).await;
            assert_eq!(p.status(&path, &old).await, 304);
            change(f, kind, id, "").await;
            assert_eq!(p.status(&path, &old).await, 200, "{kind} {path}");
        }
    }
}

#[tokio::test]
async fn removal_publication_preserves_database_error() {
    use checklist_store_events::{PublishError, publish_transaction};
    let m = MeasuredFixture::with_connections(5).await;
    let event = EventDraft::object_removal(PROJECT, Uuid::new_v4());
    let mut tx = m.f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1/0")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    let error = publish_transaction(tx, vec![event], false)
        .await
        .unwrap_err();
    let PublishError::Database(db) = error else {
        panic!("{error:?}")
    };
    assert_eq!(
        db.as_database_error().unwrap().code().as_deref(),
        Some("25P02")
    );
}

#[tokio::test]
async fn stored_delivery_states_on_all_three_reads() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let (http, _run) = Http::start(&m.f).await;
    let p = reader_for(&m.f, &http, false).await;
    for (state, expected) in [
        ("queued", "queued"),
        ("acknowledged", "acknowledged"),
        ("addressed", "addressed"),
        ("fenced", "fenced"),
        ("quarantined", "quarantined"),
        ("future", "unknown"),
    ] {
        sqlx::query("UPDATE checklist.deliveries SET state=$1 WHERE id='d'")
            .bind(state)
            .execute(&m.f.pool)
            .await
            .unwrap();
        let detail = p.data("?more=1").await;
        let answers = p.data("/answers").await;
        assert_eq!(
            detail["item"]["answers"][0]["recipients"][0]["state"],
            expected
        );
        assert_eq!(answers["rows"][0]["recipients"][0]["state"], expected);
        assert_eq!(p.data(RECEIVERS).await["rows"][0]["state"], expected);
    }
}

#[tokio::test]
async fn the_mac_app_knows_every_name_of_needs_you() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    // A ticket of the owner in a led Triage and a file of an earlier form, so that every example has a row.
    sqlx::raw_sql(
        "UPDATE checklist.tickets SET assigned_owner=true WHERE id='ticket-cache-1';
         INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES('project-identity','triage','ID-T9',1,'Batch');
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES('project-identity','member',1,'triage','ticket-cache-1',clock_timestamp());
         INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
         VALUES('lead',1,'claude',1,'active');
         INSERT INTO checklist.triage_orchestrations
             (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         VALUES('project-identity','lead',1,'triage','lead',1,'active',clock_timestamp());
         UPDATE checklist.human_requests SET details=details||jsonb_build_object('form_history',jsonb_build_array(
             jsonb_build_object('form_revision',1,'form_identity',repeat('1',64),'target_attachment_id','image',
                 'target_sha256',repeat('ab',32),'questions','[]'::jsonb))) WHERE id='r'",
    )
    .execute(&m.f.pool)
    .await
    .unwrap();
    let (http, _run) = Http::start(&m.f).await;
    let p = browser_selector::encode(PROJECT).unwrap();
    shared_pages::read_examples("browser_requests", &http, &m.f.owner.access_token, &p).await;
}
