use super::identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records as retention;
use checklist_store_runtime::retention_records as store;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

static LOCK_GATE: Mutex<()> = Mutex::const_new(());

pub(crate) async fn init_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    for project in [PROJECT, OTHER_PROJECT] {
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
            .bind(project)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES ($1,'epic','EP-1',1,'Lock fixture')",
        )
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             VALUES ($1,'open','Open','queued',1,1),($1,'done','Done','done',1,2)",
        )
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    f
}

pub(crate) async fn insert_ticket(f: &Fixture, project: &str, id: &str, key: &str, status: &str) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,$3,1,'epic',$4,'Synthetic','ready',clock_timestamp(),clock_timestamp(),
                 CASE WHEN $4<>'open' THEN clock_timestamp() END,
                 CASE WHEN $4<>'open' THEN clock_timestamp() END)",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .bind(status)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn check_sql(f: &Fixture, sql: &'static str) -> bool {
    sqlx::query_scalar(sql).fetch_one(&f.pool).await.unwrap()
}

pub(crate) async fn no_op_and_all_shared_sweeps_never_block_on_corpus_fence() {
    let _serial = LOCK_GATE.lock().await;
    let f = init_fixture().await;
    insert_ticket(&f, PROJECT, "open-ticket", "RT-1", "open").await;
    insert_ticket(&f, OTHER_PROJECT, "foreign-ticket", "RT-2", "open").await;

    assert_no_op_sweeps_skip_corpus_lock(&f).await;
    seed_all_shared_expired_preview(&f).await;
    assert_all_shared_preview_skips_corpus_lock(&f).await;
}

async fn assert_no_op_sweeps_skip_corpus_lock(f: &Fixture) {
    let mut barrier = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .execute(&mut *barrier)
        .await
        .unwrap();

    let empty = tokio::time::timeout(
        Duration::from_millis(500),
        store::retire_cleanup_previews(&f.store, PROJECT, None),
    )
    .await
    .expect("no-op preview sweep must not wait on epic_reference_fence")
    .unwrap();
    assert_eq!(empty, (0, None));

    let skipped = tokio::time::timeout(
        Duration::from_millis(500),
        store::closed_turn(&f.store, PROJECT, "open-ticket"),
    )
    .await
    .expect("not-due closed_turn must not wait on epic_reference_fence")
    .unwrap();
    assert_eq!(skipped["state"], "skipped");

    tokio::time::timeout(Duration::from_millis(500), f.store.retention_scan_turn())
        .await
        .expect("no-op retention_scan_turn must not wait on epic_reference_fence")
        .unwrap();
    barrier.commit().await.unwrap();
}

async fn seed_all_shared_expired_preview(f: &Fixture) {
    let key = Uuid::new_v4();
    let data = br#"{"previous_preview_id":"shared-only-token"}"#.as_slice();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),1)",
    )
    .bind(key)
    .bind(data.len() as i64)
    .bind(data)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES($1,0,$2)")
        .bind(key)
        .bind(data)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
            settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'only-shared','shared-only-token','open-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}',NULL),
                ($2,'foreign-holder','foreign-holder','foreign-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '40 hours',true,'{}',$3)",
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .bind(key)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn assert_all_shared_preview_skips_corpus_lock(f: &Fixture) {
    let mut barrier = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let all_shared = tokio::time::timeout(
        Duration::from_millis(500),
        store::retire_cleanup_previews(&f.store, PROJECT, None),
    )
    .await
    .expect("all-shared preview sweep must not wait on epic_reference_fence")
    .unwrap();
    assert_eq!(all_shared, (0, Some("only-shared".into())));
    barrier.commit().await.unwrap();
    assert!(
        check_sql(
            f,
            "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='only-shared')"
        )
        .await
    );
}

pub(crate) async fn retention_scan_with_large_storage_jobs_keeps_concurrent_writes_live() {
    let _serial = LOCK_GATE.lock().await;
    let f = init_fixture().await;
    let att_id = seed_done_tickets_and_shared_object(&f).await;
    seed_bulk_storage_jobs(&f, att_id, 600).await;
    let (grant_id, hold_id) = seed_transfer_fixture(&f).await;

    let started = Instant::now();
    let (done_empty, done_with_obj, retired, writes) = tokio::join!(
        store::closed_turn(&f.store, PROJECT, "done-no-obj"),
        store::closed_turn(&f.store, PROJECT, "done-with-obj"),
        store::retire_cleanup_previews(&f.store, PROJECT, None),
        run_concurrent_foreground_writes(&f, grant_id, &hold_id),
    );
    let elapsed = started.elapsed();
    assert_eq!(done_empty.unwrap()["cause"], "done_evidence");
    assert_eq!(done_with_obj.unwrap()["cause"], "done_evidence");
    assert_eq!(retired.unwrap(), (1, Some("exp-unreferenced".into())));
    writes.expect("concurrent foreground writes must not hit 1.5s lock_timeout");
    assert!(elapsed < Duration::from_millis(1200), "took {elapsed:?}");
    assert!(
        check_sql(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='exp-job-referenced')
                AND NOT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='exp-unreferenced')
                AND EXISTS(SELECT FROM checklist.storage_job_items i
                    JOIN checklist.storage_jobs j ON j.id=i.job_id
                    WHERE j.project_id='project-identity' AND j.task_id='done-with-obj'
                      AND j.cause='done_evidence' AND i.reason='shared_reference')"
        )
        .await
    );
}

pub(crate) async fn seed_done_tickets_and_shared_object(f: &Fixture) -> &'static str {
    insert_ticket(f, PROJECT, "done-no-obj", "RT-10", "done").await;
    insert_ticket(f, PROJECT, "done-with-obj", "RT-11", "done").await;
    insert_ticket(f, PROJECT, "holder-ticket", "RT-12", "open").await;
    let mut tx = f.pool.begin().await.unwrap();
    retention::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         SELECT $1,'wide-note-'||n,1,'done-with-obj','fixture','system','historical','note','all',
                'fixture note',clock_timestamp()
         FROM generate_series(1,30) n",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    let att_id = "shared-att-via-job";
    seed_managed_attachment(f, "done-with-obj", att_id).await;
    att_id
}

/// Give `ticket` one available managed attachment object named `att_id`. Its
/// only reference is the attachment link, which a closed turn ignores, so the
/// object is exclusive unless another record names `att_id`.
pub(crate) async fn seed_managed_attachment(f: &Fixture, ticket: &str, att_id: &str) {
    let object = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
             bucket,object_key,bucket_role,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,$3,'attachment',1,1,'fixture','fixture/'||$4,'managed',
                 $4||'.bin',8,sha256('fixture'::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(object)
    .bind(PROJECT)
    .bind(ticket)
    .bind(att_id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at)
         VALUES ($1,$2,1,$3,$2,$2||'.bin','managed','available',sha256('fixture'::bytea),8,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(att_id)
    .bind(ticket)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'original',$3,$4,true)",
    )
    .bind(object)
    .bind(att_id)
    .bind(PROJECT)
    .bind(ticket)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Seed completed cleanup passes, `retained` archive jobs with six item
/// descriptors each, a foreign job that references `att_id` and one preview
/// token, and two expired previews.
pub(crate) async fn seed_bulk_storage_jobs(f: &Fixture, att_id: &str, retained: i32) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,summary)
         SELECT 'pass-job-'||n,$1,1,CASE WHEN n%2=0 THEN 'ticket_cleanup_pass' ELSE 'ticket_object_delete' END,
                'completed',jsonb_build_object('fingerprint','fp-'||n),'{}'
         FROM generate_series(1,1500) n",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,summary)
         SELECT 'ret-job-'||n,$1,1,'archive_cleanup','completed',
                jsonb_build_object('seq',n,'note','synthetic-job-'||n),
                jsonb_build_object('pending_count',0,'retained_count',0)
         FROM generate_series(1,$2) n",
    )
    .bind(PROJECT)
    .bind(retained)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
         SELECT 'ret-job-'||j,'objects',i,'removed',
                jsonb_build_object('object_id',gen_random_uuid()::text,'attachment_id','att-'||j||'-'||i,'kind','attachment_original')
         FROM generate_series(1,$1) j CROSS JOIN generate_series(0,5) i",
    )
    .bind(retained)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ('pin-job',$1,1,'attachment_import','completed',
                 jsonb_build_object('previous_preview_id','exp-job-token','attachment_id',$2))",
    )
    .bind(OTHER_PROJECT)
    .bind(att_id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
            settings_revision,plan_fingerprint,created_at,historical,details)
         VALUES ($1,'exp-job-referenced','exp-job-token','holder-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}'),
                ($1,'exp-unreferenced','exp-unref-token','holder-ticket',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_transfer_fixture(f: &Fixture) -> (Uuid, String) {
    let (object, grant, hold_id) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        format!("hold-{}", Uuid::new_v4()),
    );
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
             bucket,object_key,bucket_role,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'holder-ticket','attachment',1,1,'fixture','fixture/transfer-live','managed',
                 'live.bin',8,sha256('live'::bytea),'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(object)
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,kind,state,expires_at,details)
         VALUES ($1,$2,$3,1,'reader','active',clock_timestamp()+interval '5 minutes','{}')",
    )
    .bind(&hold_id)
    .bind(PROJECT)
    .bind(object)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,
             hold_id,created_at,expires_at,issuer_id,issuer_generation)
         VALUES ($1,$2,'GET',sha256('scope'::bytea),1,'{}',8,$3,clock_timestamp(),
                 clock_timestamp()+interval '4 minutes',$4,1)",
    )
    .bind(grant)
    .bind(object)
    .bind(&hold_id)
    .bind(OWNER_ID)
    .execute(&f.pool)
    .await
    .unwrap();
    (grant, hold_id)
}

async fn run_concurrent_foreground_writes(
    f: &Fixture,
    grant_id: Uuid,
    hold_id: &str,
) -> Result<(), sqlx::Error> {
    for round in 0..6 {
        let mut tx = bounded_write(&f.pool).await?;
        insert_fixture_command(&mut tx).await?;
        sqlx::query(
            "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
             VALUES ($1,'closed_evidence',$2,$3,'holder-ticket','ready',clock_timestamp())",
        )
        .bind(Uuid::new_v4())
        .bind(format!("live-job-{round}-{}", Uuid::new_v4()))
        .bind(PROJECT)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
             VALUES ($1,$2,clock_timestamp(),clock_timestamp()+interval '2 minutes')",
        )
        .bind(Uuid::new_v4())
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE checklist.storage_holds SET revision=revision+1 WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(hold_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// A foreground write transaction with the store's 1.5 s lock wait bound.
pub(crate) async fn bounded_write(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '1500ms'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// A command row. Its insert takes the corpus fence `FOR SHARE` through the
/// `retention_proof_lock` trigger.
pub(crate) async fn insert_fixture_command(tx: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,legacy_digest,state)
         VALUES ($1,$2,$3,'fixture_write','hash','accepted')",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(Uuid::new_v4().to_string())
    .bind(PROJECT)
    .execute(tx)
    .await?;
    Ok(())
}
