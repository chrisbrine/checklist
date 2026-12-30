//! CL-889: a successor shares the files of its predecessor. Neither deletion takes a file that the
//! other round still shows, and the last one gives it to the clean-up.

use crate::deletions::Deletions;
use crate::identity_fixture::PROJECT;
use crate::opened_files::refusal;
use crate::successor_state::{change, worker};
use crate::successor_use::{decide, finish, rewrite, succeed};
use crate::suggestions::{publish, read};
use checklist_store_media_authoring::Method as A;
use serde_json::{Value, json};
use uuid::Uuid;

/// A type whose takes have a picture and a picture to compare it with.
pub(crate) async fn seed_pictures(worker: &Deletions) {
    let schema = json!({"schema_version":1,"id":"pictures","name":"Pictures","fields":[],
        "slots":[{"id":"picture","kind":"image","required":true},{"id":"reference","kind":"image"},
            {"id":"text","kind":"text"}],
        "max_candidates":4,"layout":{"kind":"image_compare","primary_slot_id":"picture","reference_slot_ids":["reference"]}});
    let seed = "INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,state,details,authored_at)
        SELECT row.id,$1,1,row.family,row.type,row.state,row.body || jsonb_build_object(
            'created_at','2026-12-02T00:00:00Z','record_references',jsonb_build_array()),clock_timestamp()
        FROM (VALUES ('pictures','media_review_type',NULL,'enabled',jsonb_build_object('enabled',true,
                'title','Pictures','adopted_revision_id','pictures-v1','draft_revision_id','pictures-v1',
                'adoptions',jsonb_build_array(jsonb_build_object('type_revision_id','pictures-v1')))),
            ('pictures-v1','media_review_type_revision','pictures',NULL,
                jsonb_build_object('type_id','pictures','schema',$2::jsonb,'rubric',''))
        ) row(id,family,type,state,body)";
    let seed = sqlx::query(seed).bind(PROJECT).bind(schema);
    seed.execute(worker.pool()).await.unwrap();
    let ticket = "WITH epic AS (
            INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'files','ID-E91',1,'Files')
        ), status AS (
            INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES($1,'files',1,'Files','active',91)
        )
        INSERT INTO checklist.tickets(project_id,id,key,revision,title,epic_id,status_id,readiness)
        VALUES($1,'files','ID-91',1,'Has its files','files','files','ready')";
    let ticket = sqlx::query(ticket).bind(PROJECT);
    ticket.execute(worker.pool()).await.unwrap();
}

/// Store a picture as its upload leaves it, and use it in the target.
async fn store(worker: &Deletions, target: &Value, ticket: Option<&str>) -> Uuid {
    let (id, sha256) = (Uuid::new_v4(), [7_u8; 32]);
    let stored = "WITH file AS (
            INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
            VALUES($1,$1,$2,$3,'media',1,1,'fixture','projects/fixture/'||$1||'/take.png','take.png',12,$4,
                'available',now(),now()) RETURNING id
        )
        INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
        SELECT id,used.kind,used.ref_id,used.representation,$2,$3,true FROM file CROSS JOIN LATERAL (VALUES
            ('object_series',id::text,'current'),('media_item_target',$5::text,'original')
        ) used(kind,ref_id,representation)";
    let stored = sqlx::query(stored).bind(id).bind(PROJECT).bind(ticket);
    let stored = stored.bind(sha256.as_slice()).bind(target.as_str());
    stored.execute(worker.pool()).await.unwrap();
    id
}

/// Populate a candidate with a picture and reference picture attached to `target`.
pub(crate) async fn attach_picture_slots(
    worker: &Deletions,
    candidate: &Value,
    target: &Value,
    ticket: Option<&str>,
) -> [Uuid; 2] {
    let files = [
        store(worker, target, ticket).await,
        store(worker, target, ticket).await,
    ];
    let slot = |(name, id): (&str, Uuid)| {
        json!({"slot_id":name,"media_kind":"image","attachment_id":id,"object_id":id,
            "object_version":1,"object_ticket_id":ticket,"size":12,"sha256":"07".repeat(32)})
    };
    let slots: Value = ["picture", "reference"]
        .into_iter()
        .zip(files)
        .map(slot)
        .collect();
    let captured =
        "details || jsonb_build_object('slots',$3::jsonb,'content_signature','pictures')";
    rewrite(worker, candidate, captured, slots).await;
    files
}

/// A published round whose take has two pictures, as the intake of selected files leaves it.
pub(crate) async fn pictures(
    worker: &Deletions,
    ticket: Option<&str>,
) -> (Value, Value, [Uuid; 2]) {
    let h = &worker.h;
    let mut round = json!({"type_id":"pictures","title":"Pictures"});
    if let Some(ticket) = ticket {
        round["task_id"] = json!(ticket);
    }
    let round = h.author(A::RoundCreate, &round).await["id"].clone();
    let item = json!({"round_id":round,"title":"Take",
        "candidates":[{"slots":[{"slot_id":"text","text":"To be a picture"}]}]});
    let item = h.author(A::ItemCreate, &item).await;
    let (target, candidate) = (
        &item["draft_target_id"],
        &item["draft_target"]["candidate_ids"][0],
    );
    let files = attach_picture_slots(worker, candidate, target, ticket).await;
    publish(worker, &round).await;
    (round, item["id"].clone(), files)
}

/// The owner can open both pictures of the item.
pub(crate) async fn shows(worker: &Deletions, round: &Value, item: &Value, files: &[Uuid]) {
    let seen = read(&worker.h, round, item).await;
    let originals = seen["originals"].as_array().unwrap();
    let mut open: Vec<&str> = Vec::new();
    for original in originals {
        assert_eq!(original["availability"], "available", "{original}");
        open.push(original["object_id"].as_str().unwrap());
    }
    open.sort_unstable();
    let mut files: Vec<String> = files.iter().map(Uuid::to_string).collect();
    files.sort();
    assert_eq!(open, files);
}

/// Delete the round. Its files with their state and reason, or the details of the refusal.
async fn delete(worker: &Deletions, round: &Value) -> Result<Vec<(Uuid, String, String)>, Value> {
    let header = worker.h.header(round, false).await;
    let args = json!({"id":round,"revision":header["revision"]});
    let operation = worker.delete(&args).await;
    let (state, code) = worker.finish(operation).await;
    if state != "succeeded" {
        let details = refusal(worker, operation).await.unwrap_or_default();
        return Err(json!({"code":code,"record_id":details["record_id"]}));
    }
    let files = "SELECT i.object_id,i.state,i.reason FROM checklist.storage_job_items i
        JOIN checklist.storage_jobs j ON j.id=i.job_id
        WHERE j.media_round_id=$1 AND i.section='files' ORDER BY i.object_id";
    let files = sqlx::query_as(files).bind(round.as_str());
    Ok(files.fetch_all(worker.pool()).await.unwrap())
}

/// What a deletion must do with every one of these files: the state and the reason.
fn all(files: &[Uuid], [state, reason]: [&str; 2]) -> Vec<(Uuid, String, String)> {
    let row = |id: &Uuid| (*id, state.into(), reason.into());
    let mut rows: Vec<_> = files.iter().map(row).collect();
    rows.sort();
    rows
}

type Shown = (Value, Value);

/// A finished round, its successor with the carried decision, and the successor of that one.
async fn chain(worker: &Deletions, ticket: Option<&str>) -> ([Shown; 3], [Uuid; 2]) {
    let h = &worker.h;
    let (first, item, files) = pictures(worker, ticket).await;
    shows(worker, &first, &item, &files).await;
    let decision = decide(h, &first, &item).await;
    finish(h, &first, &item).await;
    let (second, copy) = succeed(worker, (&first, &item), Some(&decision)).await;
    shows(worker, &second, &copy, &files).await;
    publish(worker, &second).await;
    shows(worker, &second, &copy, &files).await;
    let (third, last) = succeed(worker, (&second, &copy), None).await;
    publish(worker, &third).await;
    ([(first, item), (second, copy), (third, last)], files)
}

/// The older round can go only after its successor.
async fn waits_for(worker: &Deletions, round: &Value, successor: &Value) {
    let refused = json!({"code":"MEDIA_ROUND_REFERENCED","record_id":successor});
    assert_eq!(delete(worker, round).await, Err(refused));
}

pub(crate) async fn deletes(worker: &Deletions, round: &Value, files: &[Uuid], each: [&str; 2]) {
    assert_eq!(delete(worker, round).await, Ok(all(files, each)));
}

async fn shared(worker: &Deletions, ticket: Option<&str>) {
    let ([(first, item), (second, copy), (third, last)], files) = chain(worker, ticket).await;
    change(worker, A::RoundArchive, &first).await;
    waits_for(worker, &first, &second).await;
    change(worker, A::RoundCancel, &second).await;
    waits_for(worker, &second, &third).await;
    shows(worker, &third, &last, &files).await;
    decide(&worker.h, &third, &last).await;

    // A deletion keeps each file that an older round still shows. The last one gives them away.
    let (kept, given) = match ticket {
        Some(_) => (
            ["retained", "kept_with_ticket"],
            ["retained", "kept_with_ticket"],
        ),
        None => (
            ["retained", "shared_reference"],
            ["pending", "backup_required"],
        ),
    };
    change(worker, A::RoundCancel, &third).await;
    deletes(worker, &third, &files, kept).await;
    shows(worker, &second, &copy, &files).await;
    deletes(worker, &second, &files, kept).await;
    shows(worker, &first, &item, &files).await;
    deletes(worker, &first, &files, given).await;
}

#[checklist_test_pg::pg_test]
async fn neither_deletion_takes_a_file_that_the_other_round_shows() {
    let worker = worker().await;
    seed_pictures(&worker).await;
    shared(&worker, None).await;
    shared(&worker, Some("files")).await;
}
