use super::*;
use checklist_object_recovery::cleanup::Page;

#[path = "reason_parity.rs"]
mod reason_parity;
pub(crate) use reason_parity::{held_candidates, reason_parity};

pub(super) async fn retirement_order(g: &Gear, generation: Uuid, object: Uuid, worker: Uuid) {
    let id = generation.to_string();
    let (generation_order,job):(i64,String)=sqlx::query_as(
        "SELECT g.cleanup_proof_order,w.target_id::text
         FROM checklist.backup_generations g CROSS JOIN checklist.worker_jobs w WHERE g.id=$1 AND w.id=$2",
    ).bind(&id).bind(worker).fetch_one(&g.f.pool).await.unwrap();
    assert_backup_proof_pinned(g, &id, object, worker).await;
    let intent = prepare_proof_retirement(g, &id, &job, generation_order).await;
    let pruned = g.capture.retire(generation, &intent).await.unwrap();
    let replay = g.capture.retire(generation, &intent).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    checklist_api_backup::finish_prune(&mut tx, pruned)
        .await
        .unwrap();
    checklist_api_backup::finish_prune(&mut tx, replay)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let actual: (String, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT g.state,g.cleanup_proof_order,j.last_backup_proof_order,p.last_backup_proof_order,
           (SELECT count(*) FROM checklist.backup_object_pins WHERE backup_id=g.id),
           (SELECT count(*) FROM checklist.backup_objects WHERE backup_id=g.id)
         FROM checklist.backup_generations g CROSS JOIN checklist.storage_jobs j
         JOIN checklist.storage_job_descriptor_pages p ON p.job_id=j.id
         WHERE g.id=$1 AND j.id=$2",
    )
    .bind(&id)
    .bind(job)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(
        actual,
        (
            "retired".into(),
            generation_order,
            generation_order,
            generation_order,
            0,
            0
        )
    );
}

fn proc_memory() -> (u64, u64) {
    let data = std::fs::read_to_string("/proc/self/status").expect("Linux gate process memory");
    let value = |key| {
        data.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    (value("VmRSS:"), value("VmHWM:"))
}

pub(crate) async fn schedule_page_bytes() {
    let g = Gear::new().await;
    let project = "p".repeat(384);
    let ticket = "t".repeat(384);
    let name = "\"\\".repeat(90);
    let expected = seed_escape_heavy_schedule(&g, &project, &ticket, &name).await;
    let access = &g.f.owner.access_token;
    let mut page = g
        .routes
        .create(access, &project, &Filter::default(), Some(200))
        .await
        .unwrap();
    assert_eq!(page.summary.item_count, 201);
    let digest = page.summary.digest.clone();
    let mut observed = Vec::new();
    let mut max_bytes = 0;
    loop {
        let bytes = serde_json::to_vec(&page).unwrap().len();
        assert!(
            bytes <= 256 * 1024,
            "serialized schedule page was {bytes} bytes"
        );
        max_bytes = max_bytes.max(bytes);
        assert_eq!(page.summary.digest, digest);
        assert!(page.items.iter().all(|row| row.display_name == name));
        observed.extend(page.items.into_iter().map(|row| row.id));
        assert_eq!(page.has_more, page.next_cursor.is_some());
        let Some(cursor) = page.next_cursor else {
            break;
        };
        page = g
            .routes
            .page(access, &project, &cursor, Some(200))
            .await
            .unwrap();
    }
    assert_eq!(observed, expected);
    println!("Largest full page of escape-heavy legacy items: {max_bytes} bytes");
}

pub(crate) async fn large_schedule() {
    let (baseline, prior_peak) = proc_memory();
    let started = Instant::now();
    let g = Gear::new().await;
    ticket(&g.f.pool, "large", 365).await;
    let seeded=sqlx::query(
        "WITH ids AS MATERIALIZED (SELECT gen_random_uuid() id FROM generate_series(1,20000))
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                 bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT id,id,$1,'large','attachment',1,1,$2,
                'projects/'||$1||'/tickets/large/attachment/'||id::text||'/v1/test',
                'test',1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids",
    ).bind(PROJECT).bind(g.managed.bucket()).execute(&g.f.pool).await.unwrap().rows_affected();
    assert_eq!(seeded, 20_000);
    let seed_time = started.elapsed();
    let sample = Instant::now();
    let (before, before_peak) = proc_memory();
    let access = &g.f.owner.access_token;
    let filter = Filter {
        ticket_id: Some("large".into()),
        ..Filter::default()
    };
    let first = g
        .routes
        .create(access, PROJECT, &filter, Some(200))
        .await
        .unwrap();
    let first_page = sample.elapsed();
    assert_eq!(first.summary.item_count, 20_000);
    assert_eq!(first.summary.logical_bytes, 20_000);
    let (count, pages) = scan_large_schedule(&g, first).await;
    let (after, peak) = proc_memory();
    assert_eq!((count, pages), (20_000, 100));
    assert!(
        peak.saturating_sub(before_peak) <= 32 * 1024,
        "schedule Rust RSS grew over 32 MiB"
    );
    println!(
        "20,000 versions and {pages} pages: seed {seed_time:.3?}, first page {first_page:.3?}, all pages {:.3?}, VmRSS {baseline}/{before}/{after} KiB, VmHWM {prior_peak}/{before_peak}/{peak} KiB [initial/pre-schedule/post-schedule]",
        sample.elapsed()
    );
    assert_schedule_overflow_scoped(&g).await;
}

async fn assert_backup_proof_pinned(g: &Gear, id: &str, object: Uuid, worker: Uuid) {
    let release:Option<OffsetDateTime>=sqlx::query_scalar(
        "SELECT released_at FROM checklist.backup_object_pins WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3",
    ).bind(id).bind(object).bind(worker).fetch_one(&g.f.pool).await.unwrap();
    assert!(release.is_some());
    let mut tx = g.f.pool.begin().await.unwrap();
    let failure =
        sqlx::query("DELETE FROM checklist.backup_objects WHERE backup_id=$1 AND object_id=$2")
            .bind(id)
            .bind(object)
            .execute(&mut *tx)
            .await
            .unwrap_err();
    assert_eq!(
        failure.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    tx.rollback().await.unwrap();
}

async fn prepare_proof_retirement(
    g: &Gear,
    id: &str,
    job: &str,
    generation_order: i64,
) -> serde_json::Value {
    let locator:serde_json::Value=sqlx::query_scalar(
        "SELECT jsonb_build_object('object_id',m.id,'bucket',m.bucket,'key',m.object_key,
                   'object_revision',m.revision,'provider_version',m.provider_version,'size',m.size,'sha256',encode(m.sha256,'hex'))
         FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object WHERE g.id=$1",
    ).bind(id).fetch_one(&g.f.pool).await.unwrap();
    let intent = json!({"intent_id":Uuid::new_v4(),"manifest":locator});
    sqlx::query(
        "UPDATE checklist.backup_generations SET state='retiring',retirement=$2 WHERE id=$1",
    )
    .bind(id)
    .bind(&intent)
    .execute(&g.f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.storage_jobs SET last_backup_proof_order=$2 WHERE id=$1")
        .bind(job)
        .bind(generation_order)
        .execute(&g.f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_descriptor_pages
            (project_id,job_id,page_id,page_generation,first_item,item_count,last_backup_proof_order)
         VALUES($1,$2,'proof-audit-page','fixture-generation',0,1,$3)",
    ).bind(PROJECT).bind(job).bind(generation_order).execute(&g.f.pool).await.unwrap();
    intent
}

async fn seed_escape_heavy_schedule(
    g: &Gear,
    project: &str,
    ticket: &str,
    name: &str,
) -> Vec<Uuid> {
    let mut tx = g.f.pool.begin().await.unwrap();
    for statement in [
        "INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,
         policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
         next_ticket_number,next_epic_number,next_triage_number)
         VALUES($1,1,'Long legacy project','LONG','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_removal_fences(project_id) VALUES($1)",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'done',1,'Done','done',1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','LONG-1',1,'Fixture')",
    ] {
        sqlx::query(statement)
            .bind(project)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
                 VALUES($1,$2,1,'[]')",
    )
    .bind(project)
    .bind(OWNER_ID)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,closed_at)
                 VALUES($1,$2,'LONG-2',1,'epic','done','Legacy ticket','ready',now()-interval '365 days')")
        .bind(project).bind(ticket).execute(&mut *tx).await.unwrap();
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "WITH ids AS MATERIALIZED (SELECT gen_random_uuid() id FROM generate_series(1,201)), inserted AS (
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                 bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT id,id,$1,$2,'attachment',1,1,$3,
                'projects/'||$1||'/tickets/'||$2||'/attachment/'||id::text||'/v1/test',
                $4,1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids RETURNING id)
         SELECT id FROM inserted ORDER BY id",
    ).bind(project).bind(ticket).bind(g.managed.bucket()).bind(name).fetch_all(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    expected
}

async fn scan_large_schedule(g: &Gear, first: Page) -> (usize, usize) {
    let access = &g.f.owner.access_token;
    let mut last = None;
    let mut count = 0;
    let mut page = first;
    let digest = page.summary.digest.clone();
    let mut pages = 0;
    loop {
        for item in &page.items {
            let order = (item.due_at, item.id);
            assert!(last.is_none_or(|old| old < order));
            last = Some(order);
            count += 1;
        }
        pages += 1;
        assert_eq!(page.summary.digest, digest);
        assert!(page.items.len() <= 200);
        let Some(cursor) = page.next_cursor else {
            break;
        };
        page = g
            .routes
            .page(access, PROJECT, &cursor, Some(200))
            .await
            .unwrap();
    }
    (count, pages)
}

async fn assert_schedule_overflow_scoped(g: &Gear) {
    let access = &g.f.owner.access_token;
    ticket(&g.f.pool, "overflow", 365).await;
    sqlx::query(
        "WITH id AS (SELECT gen_random_uuid() AS value)
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                  bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT value,value,$1,'overflow','attachment',1,1,$2,
                 'projects/'||$1||'/tickets/overflow/attachment/'||value::text||'/v1/test','test',
                 1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM id",
    ).bind(PROJECT).bind(g.managed.bucket()).execute(&g.f.pool).await.unwrap();
    assert!(
        g.routes
            .create(access, PROJECT, &Filter::default(), Some(200))
            .await
            .is_err()
    );
    assert_eq!(
        g.routes
            .create(
                access,
                PROJECT,
                &Filter {
                    ticket_id: Some("overflow".into()),
                    ..Filter::default()
                },
                None
            )
            .await
            .unwrap()
            .summary
            .item_count,
        1
    );
}
