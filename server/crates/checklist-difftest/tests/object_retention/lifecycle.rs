use super::*;
use checklist_object_operations::backend::Locator;
use checklist_object_recovery::cleanup::Page;

pub(crate) async fn exercise() {
    let started = Instant::now();
    let g = Gear::new().await;
    let [
        (clear, live),
        (held, held_locator),
        (reopened, reopened_locator),
        (future, future_locator),
    ] = seed_clear_objects(&g).await;
    let backup = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (generation, lease, run) = backup_start(&g, &backup).await;
    g.capture.begin(generation).await.unwrap();
    let source_manifest = backup_finish(&g, generation, &lease, &run, 4).await;
    assert_eq!(source_manifest.len(), 64);

    let (permit, new_locator) = Box::pin(verify_frozen_lifecycle(
        &g,
        &backup,
        [clear, held, reopened, future],
        [&live, &held_locator, &reopened_locator, &future_locator],
    ))
    .await;
    Box::pin(clear_newly_due_object(&g, &new_locator)).await;
    let trash = assert_trash_expiry(&g, clear).await;
    assert_trash_read_hold(&g, clear, &trash).await;
    Box::pin(portable(&g, &backup, generation, &source_manifest)).await;
    retirement_order(&g, generation, clear, permit.job_id).await;
    println!(
        "object retention and backup gate cases: {:.2}s",
        started.elapsed().as_secs_f64()
    );
}

async fn assert_frozen_schedule_cursor(g: &Gear, held: Uuid) -> (Uuid, String) {
    let access = &g.f.owner.access_token;
    let p = g
        .routes
        .create(access, PROJECT, &Filter::default(), Some(1))
        .await
        .unwrap();
    assert_eq!(p.summary.item_count, 4);
    let old_cursor = p.next_cursor.as_deref().unwrap();
    sqlx::query("UPDATE checklist.projects SET closed_days=40,settings_revision=2 WHERE id=$1")
        .bind(PROJECT)
        .execute(&g.f.pool)
        .await
        .unwrap();
    let next = g
        .routes
        .page(access, PROJECT, old_cursor, Some(2))
        .await
        .unwrap();
    assert_eq!(next.summary.digest, p.summary.digest);
    assert_eq!(next.items[0].id, held);
    assert_eq!(next.items[0].settings_revision, 1);
    assert_eq!(
        g.routes
            .page(access, OTHER_PROJECT, old_cursor, Some(1))
            .await
            .err()
            .unwrap()
            .code(),
        "CURSOR_RESET"
    );
    let mut edited = old_cursor.to_owned();
    edited.replace_range(
        0..1,
        if old_cursor.starts_with('A') {
            "B"
        } else {
            "A"
        },
    );
    assert_eq!(
        g.routes
            .page(access, PROJECT, &edited, Some(1))
            .await
            .err()
            .unwrap()
            .code(),
        "CURSOR_RESET"
    );
    (p.summary.id, p.summary.digest)
}

async fn assert_stale_schedule_records_changes(g: &Gear, schedule: Uuid, digest: &str) {
    let access = &g.f.owner.access_token;
    let stale = g.apply(schedule, digest).await;
    let (stale_permit, stale_lease) = claim(&g.f, stale).await;
    for _ in 0..4 {
        assert_eq!(g.cleanup.step(stale_permit).await.unwrap(), Step::Recorded);
    }
    assert_eq!(g.cleanup.step(stale_permit).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&stale_lease).await.unwrap();
    let stale_result = g
        .routes
        .result(access, PROJECT, stale, 0, Some(4))
        .await
        .unwrap();
    assert_eq!(stale_result["removed_bytes"], 0);
    assert_eq!(stale_result["items"][0]["state"], "changed");
}

async fn assert_signed_schedule_required(g: &Gear, expected: [Uuid; 4]) -> Page {
    let access = &g.f.owner.access_token;
    let current = g
        .routes
        .create(access, PROJECT, &Filter::default(), Some(20))
        .await
        .unwrap();
    assert_eq!(
        current.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(current.items[3].state, "future");
    let args = json!({"schedule_id":current.summary.id,"digest":current.summary.digest});
    let signed = sign_command(&g.f, api::CLEAR_APPLY, Some(PROJECT), &args).await;
    let wrong = json!({"schedule_id":current.summary.id,"digest":"0".repeat(64)});
    assert!(
        g.routes
            .apply(access, PROJECT, &wrong, signed.mutation())
            .await
            .is_err()
    );
    assert!(
        g.routes
            .apply(
                access,
                PROJECT,
                &args,
                Mutation {
                    signature: None,
                    ..signed.mutation()
                }
            )
            .await
            .is_err()
    );
    current
}

async fn change_review_inputs(g: &Gear) {
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES($1,'pending-manifest',1,'held',sha256(convert_to('check','UTF8')),1,clock_timestamp())",
    ).bind(PROJECT).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,'pending-check',1,'held','pending-manifest','fixture','open',clock_timestamp())",
    ).bind(PROJECT).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET revision=revision+1,status_id='open',closed_at=NULL
                 WHERE project_id=$1 AND id='reopened'",
    )
    .bind(PROJECT)
    .execute(&g.f.pool)
    .await
    .unwrap();
}

async fn admit_reviewed_clear(g: &Gear, current: &Page, clear: Uuid) -> (Uuid, WorkerPermit) {
    let review = g.apply(current.summary.id, &current.summary.digest).await;
    let (permit, _old_lease) = claim(&g.f, review).await;
    assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Admitted);
    assert!(hold(&g.f.pool, clear, "late-check").await.is_err());
    assert!(sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,'review','late-check','exact',$2,'clear',true)",
    ).bind(clear).bind(PROJECT).execute(&g.f.pool).await.is_err());
    assert!(
        sqlx::query("DELETE FROM checklist.clear_schedules WHERE id=$1")
            .bind(current.summary.id)
            .execute(&g.f.pool)
            .await
            .is_err()
    );
    (review, permit)
}

async fn assert_capture_waits_for_removal(
    g: &Gear,
    backup: &BackupRecords,
) -> (Uuid, Lease, OperationRun) {
    // Admit a second capture after the removal was admitted. Its real
    // snapshot writer is unreachable until the exact admitted effect drains.
    let (second, second_lease, second_run) = backup_start(g, backup).await;
    g.capture.begin(second).await.unwrap();
    let db_path = g.scratch.join("refused-dump");
    let manifest_path = g.scratch.join("refused-manifest");
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected: 5,
    };
    assert!(matches!(
        g.capture
            .materialize(
                second,
                CaptureFiles {
                    database: &db_path,
                    manifest: &manifest_path
                },
                &writer
            )
            .await,
        Err(Error::CaptureBlocked)
    ));
    assert!(!tokio::fs::try_exists(&db_path).await.unwrap());
    (second, second_lease, second_run)
}

async fn replay_admitted_clear(g: &Gear, review: Uuid, permit: WorkerPermit, live: &Locator) {
    // Model a lost DeleteObject response. The exact live key is already
    // absent, while the shared durable worker claim expires before restart.
    g.managed.remove(live).await.unwrap();
    sqlx::query("UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(permit.job_id).execute(&g.f.pool).await.unwrap();
    let (new_permit, lease) = claim(&g.f, review).await;
    assert!(matches!(
        g.cleanup.step(permit).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Recorded);
    for _ in 0..3 {
        assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Recorded);
    }
    assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease).await.unwrap();
}

async fn assert_frozen_clear_result(g: &Gear, review: Uuid, new: Uuid, retained: [&Locator; 4]) {
    let access = &g.f.owner.access_token;
    let result = g
        .routes
        .result(access, PROJECT, review, 0, Some(10))
        .await
        .unwrap();
    println!("frozen clear result {result}");
    assert_eq!(result["removed_bytes"], 17);
    assert_eq!(result["item_count"], 4);
    assert_eq!(result["items"][1]["reason"], "pending_check");
    let items = result["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| i["state"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["removed", "newly_held", "changed", "skipped"]
    );
    assert!(
        items
            .iter()
            .all(|entry| entry["object_id"] != new.to_string())
    );
    for locator in retained {
        assert!(!g.managed.absent(locator).await.unwrap());
    }
}

async fn clear_newly_due_object(g: &Gear, new_locator: &Locator) {
    let access = &g.f.owner.access_token;
    let single = g
        .routes
        .create(
            access,
            PROJECT,
            &Filter {
                ticket_id: Some("newly-due".into()),
                ..Filter::default()
            },
            None,
        )
        .await
        .unwrap();
    let queued = g.apply(single.summary.id, &single.summary.digest).await;
    let (permit_new, lease_new) = claim(&g.f, queued).await;
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Admitted);
    assert!(!g.managed.absent(new_locator).await.unwrap());
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Recorded);
    assert!(g.managed.absent(new_locator).await.unwrap());
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease_new).await.unwrap();
}

async fn assert_trash_expiry(g: &Gear, clear: Uuid) -> String {
    // The hold is measured from the finished removal, not the copy.
    let (trash, at, due): (String, OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "SELECT o.trash_key,i.finished_at,o.trash_expires_at FROM checklist.objects o
         JOIN checklist.object_removal_intents i ON i.object_id=o.id
         WHERE o.id=$1 AND i.state='reconciled'",
    )
    .bind(clear)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!((due - at).whole_hours(), 720);
    assert!(matches!(
        g.cleanup.release(clear).await,
        Err(Error::Changed)
    ));
    assert!(
        !g.managed
            .absent(&g.managed.locator(&trash).unwrap())
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE checklist.objects SET trashed_at=clock_timestamp()-interval '32 days',
         trash_expires_at=clock_timestamp()-interval '1 day' WHERE id=$1",
    )
    .bind(clear)
    .execute(&g.f.pool)
    .await
    .unwrap();
    trash
}

async fn assert_trash_read_hold(g: &Gear, clear: Uuid, trash: &str) {
    let mut tx = g.f.pool.begin().await.unwrap();
    let trash_hold = g
        .cleanup
        .hold_trash(
            &mut tx,
            &Issuer {
                id: OWNER_ID,
                owner: true,
                capability: "trash_restore",
                write: true,
            },
            PROJECT,
            clear,
            2,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut bytes = Vec::new();
    g.cleanup.read_trash(trash_hold, &mut bytes).await.unwrap();
    assert_eq!(bytes, b"clear exact bytes");
    assert!(matches!(
        g.cleanup.release(clear).await,
        Err(Error::Changed)
    ));
    sqlx::query("UPDATE checklist.storage_holds SET state='released' WHERE id=$1")
        .bind(trash_hold.to_string())
        .execute(&g.f.pool)
        .await
        .unwrap();
    g.cleanup.release(clear).await.unwrap();
    assert!(
        g.managed
            .absent(&g.managed.locator(trash).unwrap())
            .await
            .unwrap()
    );
}

async fn seed_clear_objects(g: &Gear) -> [(Uuid, Locator); 4] {
    ticket(&g.f.pool, "clear", 400).await;
    ticket(&g.f.pool, "held", 390).await;
    ticket(&g.f.pool, "reopened", 380).await;
    ticket(&g.f.pool, "future", 5).await;
    let (clear, live) = g.object("clear", b"clear exact bytes").await;
    let (held, held_locator) = g.object("held", b"held bytes").await;
    let (reopened, reopened_locator) = g.object("reopened", b"reopened bytes").await;
    let (future, future_locator) = g.object("future", b"future bytes").await;
    [
        (clear, live),
        (held, held_locator),
        (reopened, reopened_locator),
        (future, future_locator),
    ]
}

async fn verify_frozen_lifecycle(
    g: &Gear,
    backup: &BackupRecords,
    objects: [Uuid; 4],
    locators: [&Locator; 4],
) -> (WorkerPermit, Locator) {
    let [clear, held, reopened, future] = objects;
    let [live, held_locator, reopened_locator, future_locator] = locators;
    let (schedule, digest) = assert_frozen_schedule_cursor(g, held).await;
    assert_stale_schedule_records_changes(g, schedule, &digest).await;
    let current = assert_signed_schedule_required(g, [clear, held, reopened, future]).await;
    change_review_inputs(g).await;
    // Another object is due after the review. It cannot join the old manifest.
    ticket(&g.f.pool, "newly-due", 450).await;
    let (new, new_locator) = g.object("newly-due", b"outside frozen set").await;
    let (review, permit) = admit_reviewed_clear(g, &current, clear).await;
    let (second, second_lease, second_run) = assert_capture_waits_for_removal(g, backup).await;
    replay_admitted_clear(g, review, permit, live).await;
    assert_frozen_clear_result(
        g,
        review,
        new,
        [held_locator, reopened_locator, future_locator, &new_locator],
    )
    .await;
    let _: String = backup_finish(g, second, &second_lease, &second_run, 5).await;
    (permit, new_locator)
}
