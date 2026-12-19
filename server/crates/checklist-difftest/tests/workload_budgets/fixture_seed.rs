//! Deterministic synthetic corpus seeder for workload budget runs.

use super::fixture::CANARY_TICKET_BODY;
use super::report::CorpusIdentity;
use crate::identity_fixture::{OTHER_PROJECT, PROJECT, grant_owner_project};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_object_operations::backups::ExactStorage;
use checklist_store_admission::queues::{Job, enqueue_job};
use checklist_store_retention::retention_records as retention;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) const QUEUE_PRODUCTIVE_KIND: &str = "object_cleanup";
pub(crate) const QUEUE_EMPTY_KIND: &str = "object_verify";
pub(crate) const CORPUS_NAME: &str = "wl_disposable_120t_180m_154j_12o";

pub(crate) async fn seed_corpus(pool: &PgPool, managed: &ExactStorage) -> CorpusIdentity {
    seed_projects_and_taxonomy(pool).await;
    seed_tickets_and_messages(pool).await;
    seed_events(pool).await;
    seed_objects_and_attachments(pool, managed).await;
    seed_storage_and_worker_jobs(pool).await;
    sqlx::query("VACUUM ANALYZE")
        .execute(pool)
        .await
        .expect("vacuum analyze seeded workload corpus");
    sqlx::query("VACUUM ANALYZE pg_catalog.pg_statistic, pg_catalog.pg_class")
        .execute(pool)
        .await
        .expect("vacuum catalog stats after seed analyze");
    CorpusIdentity {
        name: CORPUS_NAME,
        projects: 2,
        tickets: 120,
        messages: 180,
        objects: 12,
        storage_jobs: 154,
        worker_jobs: 4,
    }
}

async fn seed_projects_and_taxonomy(pool: &PgPool) {
    for (id, prefix, name) in [
        (PROJECT, "WL", "Workload Primary"),
        (OTHER_PROJECT, "WS", "Workload Sibling"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.projects
               (id,revision,name,key_prefix,agent_rule_changes,policy_revision,
                taxonomy_revision,settings_revision,context_revision,closed_days,
                next_ticket_number,next_epic_number,next_triage_number)
             VALUES ($1,1,$2,$3,'allowed',1,1,1,1,30,121,3,2)",
        )
        .bind(id)
        .bind(name)
        .bind(prefix)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        grant_owner_project(pool, id).await;
    }
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order,retired)
         VALUES ($1,'status-queued',1,'Queued','queued','gray',1,false),
                ($1,'status-active',1,'In progress','active','blue',2,false),
                ($1,'status-done',1,'Done','done','green',3,false)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES ($1,'epic-wl-1','WL-E1',1,'Workload Core'),
                ($1,'epic-wl-2','WL-E2',1,'Workload Ops')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    retention::save_closed_policy(&mut tx, PROJECT, ClosedPolicy::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn seed_tickets_and_messages(pool: &PgPool) {
    let brief = format!("{CANARY_TICKET_BODY} {}", "synthetic brief ".repeat(8));
    sqlx::query(
        "INSERT INTO checklist.tickets
           (project_id,id,key,revision,epic_id,title,brief,status_id,kind,priority,readiness,
            archived,trashed,purged,details,created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,
                CASE WHEN i <= 60 THEN 't-q-' || lpad(i::text, 3, '0')
                     WHEN i <= 80 THEN 't-a-' || lpad((i - 60)::text, 3, '0')
                     ELSE 't-d-' || lpad((i - 80)::text, 3, '0') END,
                'WL-' || i::text, 1,
                CASE WHEN i % 2 = 0 THEN 'epic-wl-2' ELSE 'epic-wl-1' END,
                'Synthetic ticket ' || i::text, $2,
                CASE WHEN i <= 60 THEN 'status-queued'
                     WHEN i <= 80 THEN 'status-active'
                     ELSE 'status-done' END,
                'work', 'normal', 'ready', false, false, false, '{}'::jsonb,
                clock_timestamp() - interval '320 days',
                clock_timestamp() - interval '310 days',
                CASE WHEN i > 80 THEN clock_timestamp() - interval '300 days' END,
                CASE WHEN i > 80 THEN clock_timestamp() - interval '300 days' END
         FROM generate_series(1, 120) AS i",
    )
    .bind(PROJECT)
    .bind(&brief)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.messages
           (project_id,id,revision,task_id,author,author_kind,origin,kind,
            effective_audience,body,created_at)
         SELECT $1, 'wl-msg-' || lpad(i::text, 3, '0'), 1,
                't-q-' || lpad((((i - 1) % 60) + 1)::text, 3, '0'),
                'fixture', 'system', 'historical', 'note', 'all',
                $2, clock_timestamp() - interval '1 hour'
         FROM generate_series(1, 180) AS i",
    )
    .bind(PROJECT)
    .bind(CANARY_TICKET_BODY)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_events(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    let head: i64 = sqlx::query_scalar(
        "UPDATE checklist.installation SET event_head = event_head + 60 RETURNING event_head - 60",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let now = time::OffsetDateTime::now_utc();
    for i in 1..=60_i64 {
        let seq = head + i;
        let id = Uuid::new_v4().to_string();
        let task_id = format!("t-q-{:03}", ((i - 1) % 15) + 1);
        let kind = if i % 3 == 0 {
            "task_status_changed"
        } else {
            "task_edited"
        };
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(seq)
            .bind(now)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.events
               (seq,id,occurred_at,project_id,entity_id,actor,kind,entity_kind,
                entity_revision,visibility,payload)
             VALUES($1,$2,$3,$4,$5,'fixture-actor',$6,'task',1,'project',$7)",
        )
        .bind(seq)
        .bind(&id)
        .bind(now)
        .bind(PROJECT)
        .bind(&task_id)
        .bind(kind)
        .bind(json!({"changed_fields": ["priority"], "summary": "synthetic"}))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn seed_objects_and_attachments(pool: &PgPool, managed: &ExactStorage) {
    let body = vec![b'W'; 1024];
    for idx in 1..=12_u32 {
        let id = Uuid::new_v4();
        let ticket = if idx <= 2 {
            format!("t-d-{idx:03}")
        } else {
            format!("t-q-{idx:03}")
        };
        let state = if idx > 10 { "expired" } else { "available" };
        let key = format!("projects/{PROJECT}/tickets/{ticket}/attachment/{id}/v1/body");
        let loc = managed.locator(&key).unwrap();
        let proof = managed.upload_bytes(&loc, &body).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.objects
               (id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                bucket,object_key,bucket_role,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,'attachment',1,1,$4,$5,'managed','body.bin',$6,$7,$8,now(),now())",
        )
        .bind(id)
        .bind(PROJECT)
        .bind(&ticket)
        .bind(loc.bucket())
        .bind(loc.key())
        .bind(proof.bytes as i64)
        .bind(proof.sha256.as_slice())
        .bind(state)
        .execute(pool)
        .await
        .unwrap();
        if idx <= 2 {
            let att_id = format!("wl-att-{idx}");
            sqlx::query(
                "INSERT INTO checklist.attachments
                   (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at)
                 VALUES ($1,$2,1,$3,$2,'body.bin','managed','available',$4,$5,clock_timestamp())",
            )
            .bind(PROJECT)
            .bind(&att_id)
            .bind(&ticket)
            .bind(proof.sha256.as_slice())
            .bind(proof.bytes as i64)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO checklist.object_references
                   (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
                 VALUES ($1,'attachment',$2,'original',$3,$4,true)",
            )
            .bind(id)
            .bind(&att_id)
            .bind(PROJECT)
            .bind(&ticket)
            .execute(pool)
            .await
            .unwrap();
        }
    }
}

async fn seed_storage_and_worker_jobs(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,summary)
         SELECT 'wl-pass-' || lpad(n::text, 3, '0'), $1, 1,
                CASE WHEN n % 2 = 0 THEN 'ticket_cleanup_pass' ELSE 'ticket_object_delete' END,
                'completed', jsonb_build_object('seq', n), '{}'::jsonb
         FROM generate_series(1, 150) AS n",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,summary)
         SELECT 'wl-ret-' || lpad(n::text, 2, '0'), $1, 1, 'archive_cleanup', 'completed',
                jsonb_build_object('seq', n), jsonb_build_object('pending_count', 0)
         FROM generate_series(1, 4) AS n",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    for idx in 1..=4_u32 {
        let dedupe = format!("wl-qjob-{idx}");
        let target = format!("wl-target-{idx}");
        enqueue_job(
            &mut tx,
            &Job {
                kind: QUEUE_PRODUCTIVE_KIND,
                dedupe_key: &dedupe,
                project_id: Some(PROJECT),
                machine_id: None,
                target_id: &target,
                target_generation: None,
            },
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}
