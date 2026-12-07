use super::*;

pub(crate) async fn boundaries() -> Value {
    let case = Case::new().await;
    let authorizer = case.owner();
    let (watermark, bootstrap_value) = case
        .db
        .store
        .activity_bootstrap(&authorizer, &case.key, async |db, _| {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.events")
                .fetch_one(db)
                .await?;
            Ok(count)
        })
        .await
        .unwrap();
    let before = case.history(&authorizer, TICKET, None, None).await.unwrap();
    assert_eq!(bootstrap_value, 0);
    let fillers = (0..198).map(|_| Draft {
        kind: "filler",
        entity: OTHER,
        ..Draft::ticket("filler", FEB)
    });
    append(
        &case.db.pool,
        [Draft::ticket("first", JAN), Draft::ticket("second", FEB)]
            .into_iter()
            .chain(fillers),
    )
    .await;
    let first = case
        .history(&authorizer, TICKET, Some(&before.next_cursor), Some(1))
        .await
        .unwrap();
    assert!(first.has_more);
    append(
        &case.db.pool,
        [Draft::ticket("backdated", JAN - Duration::days(20))],
    )
    .await;
    let rest = case
        .history(&authorizer, TICKET, Some(&first.next_cursor), None)
        .await
        .unwrap();
    let empty = case
        .history(&authorizer, TICKET, Some(&rest.next_cursor), None)
        .await
        .unwrap();
    let (caught_up, later_change, opaque) =
        check_boundary_replay(&case, &authorizer, &watermark).await;
    json!({"first_page":kinds(&first), "resumed":kinds(&rest),
        "cursor_subject":read_code(case.history(&authorizer, OTHER, Some(&first.next_cursor), None).await),
        "caught_up":caught_up && empty.events.is_empty(),
        "change_after_empty_page":later_change,
        "opaque":opaque && rest.events.iter().all(|e| e.get("seq").is_none())})
}

async fn check_boundary_replay(
    case: &Case,
    authorizer: &Authority,
    watermark: &str,
) -> (bool, bool, bool) {
    let page = case.event_page(authorizer, Start::Resume(watermark)).await;
    let page_changes = changes(&page.body);
    assert_eq!(page_changes.len(), 200);
    assert!(!page.caught_up);
    let halfway = frame_ids(&page.body)[0];
    let resumed = case.event_page(authorizer, Start::Resume(halfway)).await;
    let resumed = changes(&resumed.body);
    assert_eq!(resumed.len(), 200);
    assert_eq!(resumed.first().unwrap()["kind"], "second");
    assert_eq!(resumed.last().unwrap()["kind"], "backdated");
    assert_ne!(page_changes[0]["event_id"], resumed[0]["event_id"]);
    assert_eq!(page_changes[1]["event_id"], resumed[0]["event_id"]);
    let (caught_up, later_change) = check_live_replay(case, authorizer, &page.cursor).await;
    assert!(!page.body.contains("synthetic_payload"));
    assert!(page_changes.iter().all(|event| event.get("seq").is_none()));
    (
        caught_up,
        later_change,
        page_changes.iter().all(|event| event.get("seq").is_none()),
    )
}

async fn check_live_replay(case: &Case, authorizer: &Authority, cursor: &str) -> (bool, bool) {
    let last = case.event_page(authorizer, Start::Resume(cursor)).await;
    assert_eq!(changes(&last.body)[0]["kind"], "backdated");
    let idle = case.event_page(authorizer, Start::Live(&last.cursor)).await;
    append(&case.db.pool, [Draft::ticket("later", FEB)]).await;
    let later = case.event_page(authorizer, Start::Live(&idle.cursor)).await;
    assert_eq!(changes(&later.body)[0]["kind"], "later");
    (
        last.caught_up && idle.caught_up && idle.body.is_empty(),
        changes(&later.body).len() == 1,
    )
}

pub(crate) async fn hole() -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let ready = case.event_page(&auth, Start::Now).await;
    append(
        &case.db.pool,
        [
            Draft::ticket("prefix", FEB),
            Draft::ticket("newer", FEB + Duration::seconds(1)),
            Draft::ticket("late", JAN),
        ],
    )
    .await;
    let stream = case.event_page(&auth, Start::Resume(&ready.cursor)).await;
    let page = case.history(&auth, TICKET, None, None).await.unwrap();
    assert_eq!(
        changes(&stream.body)
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        kinds(&page)
    );
    retire_calendar_partition(&case).await;
    assert_eq!(
        code(
            case.db
                .store
                .activity_events(&auth, &case.key, Start::Resume(&stream.cursor))
                .await
        ),
        "CURSOR_RESET"
    );
    assert_eq!(
        read_code(
            case.history(&auth, TICKET, Some(&page.next_cursor), None)
                .await
        ),
        "CURSOR_RESET"
    );
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.event_ids WHERE seq=3")
        .fetch_one(&case.db.pool)
        .await
        .unwrap();
    assert_eq!(reserved, 1);
    let after = case.history(&auth, TICKET, None, None).await.unwrap();
    json!({"before":kinds(&page),"after":kinds(&after)})
}

async fn retire_calendar_partition(case: &Case) {
    let approval = RetirementApproval {
        identity: case.db.store.identity(),
        month: EventMonth::new(2024, Month::January).unwrap(),
        verified_backup: Uuid::new_v4(),
        covered_head: 3,
    };
    assert!(matches!(
        case.db.store.retire_event_month(&approval).await,
        Err(Error::RetentionUnproved)
    ));
    seed_retirement_proof(&case.db.pool, &approval).await;
    case.db.store.retire_event_month(&approval).await.unwrap();
    let (floor, epoch): (i64, i64) =
        sqlx::query_as("SELECT event_floor,event_window_epoch FROM checklist.installation")
            .fetch_one(&case.db.pool)
            .await
            .unwrap();
    assert_eq!((floor, epoch), (0, 1));
}

async fn seed_retirement_proof(pool: &PgPool, approval: &RetirementApproval) {
    sqlx::query(
        "WITH manifest AS (
             INSERT INTO checklist.objects
                 (id,object_series_id,kind,revision,object_version,bucket,bucket_role,object_key,
                  display_name,size,sha256,state,created_at,updated_at)
             VALUES ($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,
                     'Synthetic manifest',64,decode(repeat('00',32),'hex'),'available',now(),now())
             RETURNING id,sha256
         ), backup AS (
             INSERT INTO checklist.backup_generations
                 (id,revision,state,created_at,completed_at,verified_at,applied_event_head,manifest_object,manifest_sha256)
             SELECT $1::text,1,'complete',now(),now(),now(),$3,id,sha256 FROM manifest
             RETURNING id
         )
         INSERT INTO checklist.event_partition_retirement_approvals
             (month_start,server_id,incarnation,backup_id,covered_head)
         SELECT DATE '2024-01-01',$4,$5,id,$3 FROM backup",
    )
    .bind(approval.verified_backup)
    .bind(format!("system/backups/{0}/manifest/{0}", approval.verified_backup))
    .bind(approval.covered_head)
    .bind(approval.identity.server_id)
    .bind(approval.identity.incarnation)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn designation() -> Value {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    assert_withheld_history(&case, &auth).await;
    case.designation(
        json!({"action":"designate","session_id":agent.issuer_id,"expected_revision":0}),
    )
    .await;
    let first = case.history(&auth, TICKET, None, Some(1)).await.unwrap();
    let retired = case.event_page(&auth, Start::Now).await;
    assert_designation_revocation(&case, &auth, &retired.cursor).await;
    let fresh = case.history(&auth, TICKET, None, None).await.unwrap();
    json!({"old_stream":code(case.db.store.activity_events(&auth,&case.key,Start::Resume(&retired.cursor)).await),
        "old_history":read_code(case.history(&auth,TICKET,Some(&first.next_cursor),None).await),
        "home_readable":kinds(&fresh)==["visible"]})
}

async fn assert_withheld_history(case: &Case, auth: &Authority) {
    let ready = case.event_page(auth, Start::Now).await;
    append(
        &case.db.pool,
        (0..200).map(|_| Draft {
            project: OTHER_PROJECT,
            ..Draft::ticket("withheld", FEB)
        }),
    )
    .await;
    append(&case.db.pool, [Draft::ticket("visible", FEB)]).await;
    let hidden = case.event_page(auth, Start::Resume(&ready.cursor)).await;
    assert!(!hidden.caught_up);
    assert!(hidden.body.starts_with("event: checkpoint\n"));
    assert!(!hidden.body.contains(OTHER_PROJECT));
    let visible = case.event_page(auth, Start::Resume(&hidden.cursor)).await;
    assert_eq!(changes(&visible.body)[0]["kind"], "visible");
}

async fn assert_designation_revocation(case: &Case, auth: &Authority, cursor: &str) {
    append(
        &case.db.pool,
        [Draft {
            project: OTHER_PROJECT,
            ..Draft::ticket("granted", FEB)
        }],
    )
    .await;
    let (wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth.clone(), &HeaderMap::new(), Some(cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let mut body = response.into_body().into_data_stream();
    let first_frame = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        changes(std::str::from_utf8(&first_frame).unwrap())[0]["kind"],
        "granted"
    );
    case.designation(json!({"action":"revoke","expected_revision":1}))
        .await;
    wakes.send_replace(());
    let reset = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(reset.starts_with(b"event: reset\n"));
    assert!(
        timeout(WallDuration::from_secs(2), body.next())
            .await
            .unwrap()
            .is_none()
    );
}
