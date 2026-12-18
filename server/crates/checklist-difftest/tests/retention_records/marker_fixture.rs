//! Seeds of the CL-706 tests: fixture projects and tickets, legacy storage jobs, oversized
//! records and unproven rows, and the repair itself (migration 070233). The repair keeps
//! every row it cannot prove and retires only the rows of jobs that name no Epic.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use serde_json::{Value, json};
use uuid::Uuid;

const REPAIR: &str = include_str!(
    "../../../checklist-store-core/migrations/070233_retire_imported_storage_job_markers.sql"
);

pub(crate) async fn repair_retires_only_storage_job_markers_that_name_no_epic() {
    let f = fixture().await;
    seed_repair_cases(&f).await;
    repair(&f).await;
    let kept = marker_sources(&f).await;
    let expected = [
        "header-job",
        "invalid-job",
        "item-key-job",
        "legacy-event",
        "legacy-manifest",
        "page-job",
        "payload-corrupt-job",
        "payload-epic-job",
        "payload-event-job",
        "payload-retired-job",
        "retired-job",
        "scope-job",
    ];
    let (hashed, raw) = kept.split_last().unwrap();
    assert_eq!(raw, expected, "retired the quiet jobs only");
    assert!(hashed.starts_with("source:"), "{kept:?}");
    repair(&f).await;
    assert_eq!(marker_sources(&f).await, kept, "the repair is idempotent");
}

/// Jobs that name nothing, near misses (case, prefix) and an Epic or a retired target in
/// a header, an item key or a descriptor page, plus rows that are not storage-job rows.
async fn seed_repair_cases(f: &Fixture) {
    for project in [PROJECT, OTHER_PROJECT] {
        aged_ticket(f, project, "legacy-ticket", "open", 0).await;
    }
    aged_ticket(f, PROJECT, "large-holder", "open", 0).await;
    let jobs = [
        ("quiet-job", PROJECT, "{}", r#"{"note":"plain"}"#),
        (
            "near-miss-job",
            PROJECT,
            r#"{"note":"epic-1"}"#,
            r#"{"Epic":"EPIC"}"#,
        ),
        ("other-quiet-job", OTHER_PROJECT, "{}", "{}"),
        ("header-job", PROJECT, r#"{"epic_id":"epic"}"#, "{}"),
        ("item-key-job", PROJECT, "{}", r#"{"epic":1}"#),
        ("retired-job", PROJECT, "{}", r#"{"note":"retired-epic"}"#),
        ("page-job", PROJECT, "{}", "{}"),
        ("scope-job", PROJECT, "{}", "{}"),
        ("invalid-job", PROJECT, "{}", "{}"),
    ];
    let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    for (id, project, details, fields) in jobs {
        let item = json!({"object_id": Uuid::new_v4().to_string(), "fields": parse(fields)});
        let job = (project, id, "done_evidence", "completed");
        legacy_job(f, job, &parse(details), &[item], None).await;
    }
    seed_detached_cases(f).await;
    sqlx::query(
        "INSERT INTO checklist.storage_job_descriptor_pages
             (project_id,job_id,page_id,page_generation,first_item,item_count)
         VALUES ($1,'page-job','epic','generation',0,1)",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    seed_repair_markers(f).await;
    large_record(f, "large-holder", "unrelated-token").await;
    // Only an oversized write can refuse a retired target, so retire it last.
    sqlx::query("INSERT INTO checklist.retired_epic_targets(target) VALUES ('retired-epic')")
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_repair_markers(f: &Fixture) {
    let oversized = [
        ("quiet-job", PROJECT),
        ("near-miss-job", PROJECT),
        ("other-quiet-job", OTHER_PROJECT),
        ("header-job", PROJECT),
        ("item-key-job", PROJECT),
        ("retired-job", PROJECT),
        ("page-job", PROJECT),
        // The job is in PROJECT; a row naming it in another project is not its row.
        ("scope-job", OTHER_PROJECT),
        // A raw legacy ID that is not a storage job.
        ("legacy-manifest", PROJECT),
    ];
    for (id, project) in oversized {
        insert_marker(f, ("record", id, project, "payload_too_large")).await;
    }
    insert_marker(f, ("record", "invalid-job", PROJECT, "invalid_payload")).await;
    insert_marker(f, ("event", "legacy-event", PROJECT, "payload_too_large")).await;
}

/// Jobs as import stores a header body over 122,880 bytes: `details` empty and the body
/// in `legacy_payload_id`. Only the quiet one, over 2 MB like production's, is proved.
async fn seed_detached_cases(f: &Fixture) {
    epic_history_event(f, "epic-history-event").await;
    let bodies = [
        ("payload-quiet-job", 2_100_000, "note", "plain"),
        ("payload-epic-job", 200_000, "epic_id", "epic"),
        ("payload-retired-job", 200_000, "note", "retired-epic"),
        (
            "payload-event-job",
            200_000,
            "history",
            "epic-history-event",
        ),
        ("payload-corrupt-job", 300_000, "note", "plain"),
    ];
    for (id, pad, field, value) in bodies {
        let body = json!({"pad": "x".repeat(pad), field: value}).to_string();
        let payload = detached_payload(f, &body).await;
        let job = (PROJECT, id, "done_evidence", "completed");
        legacy_job(f, job, &json!({}), &[], Some(payload)).await;
        insert_marker(f, ("record", id, PROJECT, "payload_too_large")).await;
    }
    // A missing part: the body cannot be read back, so it proves nothing.
    sqlx::query(
        "DELETE FROM checklist.payload_parts WHERE ordinal=0 AND payload_id=(
             SELECT legacy_payload_id FROM checklist.storage_jobs WHERE id='payload-corrupt-job')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

/// An `epic_created` event of the Epic `epic`; Epic deletion targets its ID too.
async fn epic_history_event(f: &Fixture, id: &str) {
    sqlx::query(
        "WITH head AS (
             UPDATE checklist.installation SET event_head=event_head+1 RETURNING event_head
         ), reserved AS (
             INSERT INTO checklist.event_ids(id,seq,occurred_at)
             SELECT $2,event_head,clock_timestamp() FROM head RETURNING id,seq,occurred_at
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,
             entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$1,'epic','fixture','epic_created','epic','project','{}'
         FROM reserved",
    )
    .bind(PROJECT)
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Both fixture projects with their work fence, the Epic `epic` and three statuses.
pub(crate) async fn fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    for project in [PROJECT, OTHER_PROJECT] {
        let statements = [
            "INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)",
            "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ($1,'epic','EP-1',1,'Epic')",
            "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
             VALUES ($1,'open','Open','queued',1,1),($1,'done','Done','done',1,2),
                    ($1,'canceled','Canceled','canceled',1,3)",
        ];
        for sql in statements {
            sqlx::query(sql)
                .bind(project)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
    }
    tx.commit().await.unwrap();
    f
}

/// One available managed original of `ticket`, linked only through its attachment, so
/// it is exclusive unless another record names `attachment`.
pub(crate) async fn managed_original(f: &Fixture, ticket: &str, attachment: &str) {
    let object = Uuid::new_v4();
    let statements = [
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
             bucket,object_key,bucket_role,display_name,size,sha256,state,created_at,updated_at)
         SELECT $1,$1,$2,$3,'attachment',1,1,'fixture','fixture/'||$4,'managed',$4||'.bin',8,
                sha256('fixture'::bytea),'available',now,now FROM clock_timestamp() now",
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,
             availability,sha256,size,created_at)
         SELECT $2,$4,1,$3,$4,$4||'.bin','managed','available',sha256('fixture'::bytea),8,
                clock_timestamp() WHERE $1 IS NOT NULL",
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,
             ticket_id,active) VALUES ($1,'attachment',$4,'original',$2,$3,true)",
    ];
    let mut tx = f.pool.begin().await.unwrap();
    for sql in statements {
        sqlx::query(sql)
            .bind(object)
            .bind(PROJECT)
            .bind(ticket)
            .bind(attachment)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

/// A legacy `ticket_object_delete` job of `legacy-ticket` with one item per descriptor
/// and, like an imported header body over 122,880 bytes, an optional detached body.
pub(crate) async fn legacy_job(
    f: &Fixture,
    job: (&str, &str, &str, &str),
    details: &Value,
    items: &[Value],
    legacy_payload: Option<Uuid>,
) {
    let (project, id, cause, state) = job;
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,cause,revision,kind,state,created_at,
             details,legacy_payload_id)
         VALUES ($2,$1,'legacy-ticket',$3,1,'ticket_object_delete',$4,'2026-10-23T00:00:00Z',$5,$6)",
    )
    .bind(project)
    .bind(id)
    .bind(cause)
    .bind(state)
    .bind(details)
    .bind(legacy_payload)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
         SELECT $1,'objects',item.ordinal-1,'removed',item.doc
         FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS item(doc,ordinal)",
    )
    .bind(id)
    .bind(Value::from(items.to_vec()))
    .execute(&f.pool)
    .await
    .unwrap();
}

/// An evidence record of `ticket` whose detached body is over the index bound and names
/// `token`. Its trigger records the row that `large_records` proves by streaming.
pub(crate) async fn large_record(f: &Fixture, ticket: &str, token: &str) {
    let text = json!({"pad": "x".repeat(2_100_000), "named": token}).to_string();
    let payload = detached_payload(f, &text).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details,payload_id)
         VALUES ($2||'-evidence',$1,$2,'source_capture',1,'historical','{}',$3)",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(payload)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// `text` as a detached payload in 256 KiB parts.
pub(crate) async fn detached_payload(f: &Fixture, text: &str) -> Uuid {
    let parts: Vec<&[u8]> = text.as_bytes().chunks(256 * 1024).collect();
    let payload = Uuid::new_v4();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
         SELECT $1,octet_length(body),sha256(body),$3 FROM (SELECT string_agg(part,''::bytea ORDER BY n) AS body
             FROM unnest($2::bytea[]) WITH ORDINALITY AS split(part,n)) whole",
    )
    .bind(payload)
    .bind(&parts)
    .bind(parts.len() as i32)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT $1,part.ordinal-1,part.data FROM unnest($2::bytea[]) WITH ORDINALITY AS part(data,ordinal)",
    )
    .bind(payload)
    .bind(&parts)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    payload
}

/// A ticket closed `age` days ago, unless it is open.
pub(crate) async fn aged_ticket(f: &Fixture, project: &str, id: &str, status: &str, age: i32) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,$2,'IM-'||(SELECT count(*)+1 FROM checklist.tickets WHERE project_id=$1),1,'epic',$3,
                'Synthetic','ready',t,t,CASE WHEN $3<>'open' THEN t END,CASE WHEN $3<>'open' THEN t END
         FROM (SELECT clock_timestamp()-make_interval(days=>$4) AS t) aged",
    )
    .bind(project)
    .bind(id)
    .bind(status)
    .bind(age)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn insert_marker(f: &Fixture, marker: (&str, &str, &str, &str)) {
    let (kind, id, project, reason) = marker;
    sqlx::query(
        "INSERT INTO checklist.epic_unproven_sources(source_kind,source_id,source_project_id,reason)
         VALUES ($1,$2,$3,$4)",
    )
    .bind(kind)
    .bind(id)
    .bind(project)
    .bind(reason)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// Run migration 070233 again, as the deploy runs it on the live store.
pub(crate) async fn repair(f: &Fixture) {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::raw_sql(REPAIR).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// The source IDs of every unproven row, hashed index sources last.
pub(crate) async fn marker_sources(f: &Fixture) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT source_id::text FROM checklist.epic_unproven_sources
         ORDER BY source_id LIKE 'source:%',source_id COLLATE \"C\"",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap()
}
