//! Seeds reference-graph, object-hold, protected-receipt, and safety-blocked
//! tickets for the 21-kind CL-888 equivalence fixture.

use super::equivalence_seed::SeededUniverse;
use super::fixture::{
    AGED_HOURS, CommandSeed, insert_command, insert_payload, seed_note, seed_ticket_at,
};
use super::identity_fixture::{OTHER_PROJECT, PROJECT};
use super::oracle::OracleTicketSpec;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

/// Ticket 2 (`t-02-refs`): exercises 15. epic_refs_to (direct + transitive),
/// 16. storage_jobs/items, 17. cleanup_previews (inline+detached),
/// 18. epic_unproven_sources (payload_too_large), and 19. object holds.
pub(crate) async fn seed_purgable_refs_and_objects_ticket(pool: &PgPool, u: &mut SeededUniverse) {
    let tid = "t-02-refs";
    seed_ticket_at(pool, PROJECT, tid, "CL-8882", "st-done", AGED_HOURS).await;
    let notes = [
        ("n-02-excl", "exclusive"),
        ("n-02-epic", "ref n-02-trans"),
        ("n-02-trans", "transitive target"),
        ("n-02-job", "job target"),
        ("n-02-prev", "preview target"),
        ("n-02-large", "large target"),
    ];
    for (nid, body) in notes {
        seed_note(pool, PROJECT, nid, tid, body, AGED_HOURS).await;
    }
    seed_shared_ref_anchors(pool).await;
    let objects = seed_object_holds(pool, tid, u).await;

    u.tickets.push(OracleTicketSpec {
        task_id: tid.into(),
        notes: notes.iter().map(|(id, _)| (*id).into()).collect(),
        shared_by_epic: vec!["n-02-epic".into(), "n-02-trans".into()],
        shared_by_job: vec!["n-02-job".into()],
        shared_by_preview: vec!["n-02-prev".into()],
        shared_by_large: vec!["n-02-large".into()],
        safety_reason: None,
        objects,
    });
}

async fn seed_shared_ref_anchors(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,
             kind,effective_audience,body,created_at,details)
         VALUES ($1,'n-live-ref',1,'live-holder','fixture','system','historical','note','all',
                 'keeps n_epic',clock_timestamp(),jsonb_build_object('ref','n-02-epic'))",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.messages SET details=jsonb_build_object('child','n-02-trans')
         WHERE project_id=$1 AND id='n-02-epic'",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,revision,kind,state,
             created_at,updated_at,details,summary)
         VALUES ('job-ref-cl888',$1,'live-holder',1,'archive_cleanup','completed',
                 clock_timestamp(),clock_timestamp(),jsonb_build_object('note','n-02-job'),'{}')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    let prev_pay = insert_payload(pool, br#"{"keep":"n-02-prev"}"#).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
             task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'prev-cl888','prev-tok-888','foreign-holder',1,1,1,'fp',
                 clock_timestamp(),true,'{}',$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(prev_pay)
    .execute(pool)
    .await
    .unwrap();

    let large_body = format!(
        r#"{{"pad":"{}","keep":"n-02-large"}}"#,
        "w".repeat(2_100_000)
    );
    let large_pay = insert_payload(pool, large_body.as_bytes()).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details,payload_id)
         VALUES ('wf-large-cl888',$1,'checkpoint',1,'{}',$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(large_pay)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_object_holds(
    pool: &PgPool,
    tid: &str,
    u: &mut SeededUniverse,
) -> Vec<(Uuid, Option<String>)> {
    let (obj_held, obj_backup) = (Uuid::new_v4(), Uuid::new_v4());
    for (oid, hold, name) in [(obj_held, true, "held"), (obj_backup, false, "unbacked")] {
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                 object_version,bucket,object_key,bucket_role,display_name,size,sha256,state,hold,
                 created_at,updated_at)
             VALUES ($1,$1,$2,$3,'attachment',1,1,'fixture','cl888/'||$4,'managed',$4||'.bin',
                     5,sha256('hello'::bytea),'available',$5,
                     clock_timestamp()-interval '240 hours',clock_timestamp()-interval '240 hours')",
        )
        .bind(oid)
        .bind(PROJECT)
        .bind(tid)
        .bind(name)
        .bind(hold)
        .execute(pool)
        .await
        .unwrap();
        let att_id = format!("att-{name}");
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,
                 mode,availability,sha256,size,created_at)
             VALUES ($1,$2,1,$3,$2,$2||'.bin','managed','available',sha256('hello'::bytea),5,
                     clock_timestamp()-interval '240 hours')",
        )
        .bind(PROJECT)
        .bind(&att_id)
        .bind(tid)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
                 project_id,ticket_id,active,linked_at)
             VALUES ($1,'attachment',$2,'original',$3,$4,true,clock_timestamp()-interval '240 hours')",
        )
        .bind(oid)
        .bind(&att_id)
        .bind(PROJECT)
        .bind(tid)
        .execute(pool)
        .await
        .unwrap();
    }
    u.object_ids.extend([obj_held, obj_backup]);
    vec![
        (obj_held, Some("held".into())),
        (obj_backup, Some("backup_required".into())),
    ]
}

/// 11. Protected receipt (`PURGE_RECEIPT_PROTECTED`).
pub(crate) async fn seed_protected_tickets(pool: &PgPool, u: &mut SeededUniverse) {
    let tid_prot = "t-03-prot";
    seed_ticket_at(pool, PROJECT, tid_prot, "CL-8883", "st-done", AGED_HOURS).await;
    insert_command(
        pool,
        CommandSeed {
            id: "cmd-prot-receipt",
            project: Some(PROJECT),
            method: "task_get",
            receipt_kind: "command",
            state: "succeeded",
            result: Some(json!({"task_id": tid_prot})),
            payload: None,
            protected: true,
            digest: "d-prot",
        },
    )
    .await;
    u.command_ids.push("cmd-prot-receipt".into());
    u.tickets
        .push(OracleTicketSpec::simple(tid_prot, Vec::new(), None));
}

/// 21. Safety & unsettled-work holds (`OWNER_REQUEST_PENDING`).
pub(crate) async fn seed_safety_blocked_tickets(pool: &PgPool, u: &mut SeededUniverse) {
    let tid = "t-04-safe";
    seed_ticket_at(pool, PROJECT, tid, "CL-8884", "st-done", AGED_HOURS).await;
    sqlx::query(
        "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
             requester_label,form_revision,blocking,state,created_at,form)
         VALUES ($1,'hr-cl888',1,$2,'system','fixture',1,false,'pending',
                 clock_timestamp()-interval '240 hours','{}')",
    )
    .bind(PROJECT)
    .bind(tid)
    .execute(pool)
    .await
    .unwrap();
    u.tickets.push(OracleTicketSpec::simple(
        tid,
        Vec::new(),
        Some("OWNER_REQUEST_PENDING"),
    ));
}
