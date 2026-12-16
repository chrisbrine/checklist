//! Fixtures and probes that the retention tests and the opt-in retention
//! measurements share.

use super::identity_fixture::{Fixture, OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records as retention;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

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

pub(crate) async fn fence_free(pool: &PgPool) -> bool {
    let mut probe = pool.begin().await.unwrap();
    let free = sqlx::query(
        "SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE NOWAIT",
    )
    .execute(&mut *probe)
    .await
    .is_ok();
    probe.rollback().await.unwrap();
    free
}
