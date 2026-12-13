use super::*;

async fn next_event_page(body: &mut BodyDataStream) -> String {
    let bytes = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn event_names(wire: &str) -> Vec<&str> {
    wire.lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect()
}

async fn assert_live_frontier(case: &Case, auth: &Authority, start: Start<'_>) {
    let at_frontier = case.event_page(auth, start).await;
    assert!(at_frontier.caught_up && at_frontier.body.is_empty());
}

async fn bootstrap_cursor(case: &Case, auth: &Authority) -> String {
    case.db
        .store
        .activity_bootstrap(auth, &case.key, async |_, _| Ok(()))
        .await
        .unwrap()
        .0
}

pub(crate) async fn empty_replay_sends_ready_for_both_cursor_forms() {
    let case = Case::new().await;
    let auth = case.owner();
    let (wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    for reconnect in [false, true] {
        let cursor = bootstrap_cursor(&case, &auth).await;
        let mut headers = HeaderMap::new();
        if reconnect {
            headers.insert("last-event-id", HeaderValue::from_str(&cursor).unwrap());
        }
        let response = events
            .response(auth.clone(), &headers, (!reconnect).then_some(&cursor))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let ready = next_event_page(&mut body).await;
        assert_eq!(event_names(&ready), ["ready"]);
        let ids = frame_ids(&ready);
        assert_eq!(ids.len(), 1);
        assert_live_frontier(&case, &auth, Start::Live(ids[0])).await;

        append(&case.db.pool, [Draft::ticket("live", FEB)]).await;
        wakes.send_replace(());
        let live = next_event_page(&mut body).await;
        assert_eq!(event_names(&live), ["change"]);
        assert_eq!(changes(&live)[0]["kind"], "live");
    }
}

pub(crate) async fn paged_replay_sends_ready_at_the_frontier() {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    let cursor = bootstrap_cursor(&case, &auth).await;
    append(
        &case.db.pool,
        (0..200).map(|_| Draft::ticket("first-page", FEB)).chain([
            Draft::ticket("last-visible", FEB),
            Draft {
                project: OTHER_PROJECT,
                ..Draft::ticket("withheld", FEB)
            },
        ]),
    )
    .await;
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth.clone(), &HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let ready_cursor = read_paged_frontier(&mut body).await;
    assert_live_frontier(&case, &auth, Start::Live(&ready_cursor)).await;
    assert_eq!(
        code(
            case.db
                .store
                .activity_events(&case.owner(), &case.key, Start::Resume(&ready_cursor))
                .await
        ),
        "CURSOR_RESET"
    );
}

async fn read_paged_frontier(body: &mut BodyDataStream) -> String {
    let first = next_event_page(body).await;
    assert_eq!(event_names(&first), vec!["change"; 200]);
    let last = next_event_page(body).await;
    assert_eq!(event_names(&last), ["change", "checkpoint", "ready"]);
    assert_eq!(changes(&last)[0]["kind"], "last-visible");
    let ids = frame_ids(&last);
    assert_eq!(ids.len(), 3);
    assert_ne!(ids[0], ids[2]);
    assert_eq!(ids[1], ids[2]);
    ids[2].to_owned()
}

pub(crate) async fn reset_before_the_frontier_closes_without_ready() {
    let case = Case::new().await;
    let auth = case.owner();
    let cursor = bootstrap_cursor(&case, &auth).await;
    append(
        &case.db.pool,
        (0..201).map(|_| Draft::ticket("replay", FEB)),
    )
    .await;
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth, &HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = next_event_page(&mut body).await;
    assert_eq!(event_names(&first), vec!["change"; 200]);

    sqlx::query("UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1")
        .execute(&case.db.pool)
        .await
        .unwrap();
    let reset = next_event_page(&mut body).await;
    assert_eq!(event_names(&reset), ["reset"]);
    assert!(frame_ids(&reset).is_empty());
    assert!(
        timeout(WallDuration::from_secs(2), body.next())
            .await
            .unwrap()
            .is_none()
    );
}

pub(crate) async fn listener_gap_uses_durable_catch_up() {
    let case = Case::new().await;
    let auth = case.owner();
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events.response(auth, &HeaderMap::new(), None).await;
    let mut body = response.into_body().into_data_stream();
    let ready = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ready.starts_with(b"event: ready\n"));
    // Commit directly to the fixture journal without invoking the watch sender.
    append(&case.db.pool, [Draft::ticket("missed-notice", FEB)]).await;
    let update = timeout(WallDuration::from_secs(18), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        changes(std::str::from_utf8(&update).unwrap())[0]["kind"],
        "missed-notice"
    );
}

pub(crate) async fn scoped_backup_history() {
    let case = Case::new().await;
    let auth = case.owner();
    seed_scoped_backup(&case).await;
    let lead = case
        .history_page(
            &auth,
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Backup,
                after: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert!(lead.has_more);
    assert_eq!(lead.events.len(), 1);
    let data = &lead.events[0]["data"];
    assert_eq!([&data["command_id"], &data["qualification_name"]], ["historical-command", "audit"]);
    assert_eq!(data["captured_at"], "2024-02-01T00:00:00Z");
    assert!(data["verified_at"].is_string());
    assert!(data.get("private_locator").is_none() && data.get("project_ids").is_none());
    let rest = case
        .history_page(
            &auth,
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Backup,
                after: Some(&lead.next_cursor),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert!(!rest.has_more);
    assert_eq!(rest.events[0]["data"]["reason"], "scoped backup");
    assert_eq!(
        read_code(
            case.history_page(
                &auth,
                HistoryQuery {
                    project: OTHER_PROJECT,
                    subject: HistorySubject::Backup,
                    after: Some(&lead.next_cursor),
                    limit: Some(1)
                }
            )
            .await
        ),
        "CURSOR_RESET"
    );
}

async fn seed_scoped_backup(case: &Case) {
    let backup = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,details)
        VALUES($1,1,'complete',$2,$2,$3)",
    )
    .bind(backup.to_string())
    .bind(FEB)
    .bind(json!({"command_id":"historical-command","qualification_name":"audit",
            "captured_at":"2024-02-01T00:00:00Z","private_locator":"operator-only"}))
    .execute(&case.db.pool)
    .await
    .unwrap();
    let mut tx = case.db.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.installation SET event_head=3")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (seq, project, data) in [
        (
            1_i64,
            None,
            json!({"origin":"human_ui","project_ids":[OTHER_PROJECT],"operation_id":backup}),
        ),
        (
            2_i64,
            None,
            json!({"origin":"human_ui","project_ids":[PROJECT],"operation_id":backup,"private_locator":"remove"}),
        ),
        (
            3_i64,
            Some(PROJECT),
            json!({"origin":"agent","reason":"scoped backup"}),
        ),
    ] {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(seq)
            .bind(FEB)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.events(seq,id,occurred_at,project_id,entity_id,actor,kind,
                     entity_kind,entity_revision,visibility,payload)
             VALUES($1,$2,$3,$4,$4,'fixture-actor','backup_created','project',1,'project',$5)",
        )
        .bind(seq)
        .bind(id)
        .bind(FEB)
        .bind(project)
        .bind(data)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}
