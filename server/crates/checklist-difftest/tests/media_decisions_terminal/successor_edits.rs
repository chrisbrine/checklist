//! CL-889 rework: editing a successor item with pictures keeps managed object_references on the
//! new target, releases unpublished Draft targets, protects published targets, and publication
//! enforces live ticket and reference ticket_id agreement.

use crate::deletions::Deletions;
use crate::identity_fixture::PROJECT;
use crate::successor_files::{attach_picture_slots, deletes, pictures, seed_pictures, shows};
use crate::successor_state::{change, worker};
use crate::successor_use::{decide, finish, succeed, update};
use crate::suggestions::{publish, read, try_publish};
use checklist_store_media_authoring::Method as A;
use serde_json::{Value, json};
use uuid::Uuid;

async fn assert_refs(worker: &Deletions, target: &Value, expected: &[Uuid]) {
    let sql = "SELECT object_id FROM checklist.object_references
        WHERE project_id=$1 AND ref_kind='media_item_target' AND ref_id=$2
          AND representation='original' AND active ORDER BY object_id";
    let actual: Vec<Uuid> = sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(target.as_str())
        .fetch_all(worker.pool())
        .await
        .unwrap();
    let mut expected = expected.to_vec();
    expected.sort();
    assert_eq!(actual, expected);
}

async fn active_target_ref_count(worker: &Deletions, objects: &[Uuid]) -> i64 {
    let sql = "SELECT count(*)::bigint FROM checklist.object_references
        WHERE project_id=$1 AND ref_kind='media_item_target' AND representation='original'
          AND active AND object_id=ANY($2)";
    sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(objects)
        .fetch_one(worker.pool())
        .await
        .unwrap()
}

struct TwoTakes {
    round: Value,
    item: Value,
    take_a: Value,
    files_a: [Uuid; 2],
    files_b: [Uuid; 2],
}

async fn two_picture_takes(worker: &Deletions, publish_round: bool) -> TwoTakes {
    let h = &worker.h;
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"pictures","title":"Pair"}),
        )
        .await["id"]
        .clone();
    let item = json!({"round_id":round,"title":"Take","candidates":[
        {"slots":[{"slot_id":"text","text":"Take A"}]},
        {"slots":[{"slot_id":"text","text":"Take B"}]}]});
    let item = h.author(A::ItemCreate, &item).await;
    let target = &item["draft_target_id"];
    let cands = item["draft_target"]["candidate_ids"].as_array().unwrap();
    let files_a = attach_picture_slots(worker, &cands[0], target, None).await;
    let files_b = attach_picture_slots(worker, &cands[1], target, None).await;
    if publish_round {
        publish(worker, &round).await;
    }
    TwoTakes {
        round,
        item: item["id"].clone(),
        take_a: cands[0].clone(),
        files_a,
        files_b,
    }
}

async fn assert_title_edit(
    worker: &Deletions,
    (second, copy): (&Value, &Value),
    first_pub: &Value,
    all_four: &[Uuid],
) -> Value {
    let seen0 = read(&worker.h, second, copy).await;
    let t_s0 = seen0["draft_target_id"].clone();
    assert_refs(worker, &t_s0, all_four).await;

    let edit1 = update(&worker.h, &seen0, json!({"title":"Retitled"}))
        .await
        .unwrap();
    let t_s1 = edit1["draft_target_id"].clone();
    assert_ne!(t_s1, t_s0);
    shows(worker, second, copy, all_four).await;
    assert_refs(worker, &t_s1, all_four).await;
    assert_refs(worker, &t_s0, &[]).await;
    assert_refs(worker, first_pub, all_four).await;
    t_s1
}

async fn assert_subset_edit(
    worker: &Deletions,
    (second, copy): (&Value, &Value),
    pair: &TwoTakes,
    t_s1: &Value,
) -> Value {
    let seen1 = read(&worker.h, second, copy).await;
    let subset = json!({"candidates":[{"candidate_id":pair.take_a}]});
    let edit2 = update(&worker.h, &seen1, subset).await.unwrap();
    let t_s2 = edit2["draft_target_id"].clone();
    shows(worker, second, copy, &pair.files_a).await;
    assert_refs(worker, &t_s2, &pair.files_a).await;
    assert_refs(worker, t_s1, &[]).await;
    t_s2
}

async fn assert_post_publish_edits(
    worker: &Deletions,
    round: &Value,
    item: &Value,
    pub_target: &Value,
    files: &[Uuid],
) {
    let seen = read(&worker.h, round, item).await;
    let edit1 = update(&worker.h, &seen, json!({"title":"Open edit 1"}))
        .await
        .unwrap();
    let draft1 = edit1["draft_target_id"].clone();
    assert_refs(worker, pub_target, files).await;
    assert_refs(worker, &draft1, files).await;
    shows(worker, round, item, files).await;

    let seen = read(&worker.h, round, item).await;
    let edit2 = update(&worker.h, &seen, json!({"title":"Open edit 2"}))
        .await
        .unwrap();
    let draft2 = edit2["draft_target_id"].clone();
    assert_refs(worker, &draft1, &[]).await;
    assert_refs(worker, &draft2, files).await;
    assert_refs(worker, pub_target, files).await;
}

async fn assert_standalone_draft_drop(worker: &Deletions) {
    let pair = two_picture_takes(worker, false).await;
    let seen = read(&worker.h, &pair.round, &pair.item).await;
    let kept = json!({"candidates":[{"candidate_id":pair.take_a}]});
    let updated = update(&worker.h, &seen, kept).await.unwrap();
    assert_refs(worker, &updated["draft_target_id"], &pair.files_a).await;
    assert_eq!(active_target_ref_count(worker, &pair.files_b).await, 0);
    shows(worker, &pair.round, &pair.item, &pair.files_a).await;
    publish(worker, &pair.round).await;
    shows(worker, &pair.round, &pair.item, &pair.files_a).await;
}

/// Editing a successor item (title-only or subset of borrowed picture takes) retains active
/// object_references on the new target, releases unpublished Draft targets, protects published
/// targets, and publishes and deletes cleanly.
#[checklist_test_pg::pg_test]
async fn editing_a_successor_with_pictures_keeps_refs_releases_drafts_and_protects_published() {
    let worker = worker().await;
    seed_pictures(&worker).await;
    let pair = two_picture_takes(&worker, true).await;
    let all_four = [
        pair.files_a[0],
        pair.files_a[1],
        pair.files_b[0],
        pair.files_b[1],
    ];
    let first_pub = read(&worker.h, &pair.round, &pair.item).await["target"]["id"].clone();
    let decision = decide(&worker.h, &pair.round, &pair.item).await;
    finish(&worker.h, &pair.round, &pair.item).await;

    let (second, copy) = succeed(&worker, (&pair.round, &pair.item), Some(&decision)).await;
    let t_s1 = assert_title_edit(&worker, (&second, &copy), &first_pub, &all_four).await;
    let t_s2 = assert_subset_edit(&worker, (&second, &copy), &pair, &t_s1).await;

    publish(&worker, &second).await;
    let t_s2_pub = read(&worker.h, &second, &copy).await["target"]["id"].clone();
    shows(&worker, &second, &copy, &pair.files_a).await;
    assert_refs(&worker, &t_s2, &[]).await;
    assert_post_publish_edits(&worker, &second, &copy, &t_s2_pub, &pair.files_a).await;

    change(&worker, A::RoundCancel, &second).await;
    deletes(
        &worker,
        &second,
        &all_four,
        ["retained", "shared_reference"],
    )
    .await;
    shows(&worker, &pair.round, &pair.item, &all_four).await;
    change(&worker, A::RoundArchive, &pair.round).await;
    deletes(
        &worker,
        &pair.round,
        &all_four,
        ["pending", "backup_required"],
    )
    .await;

    assert_standalone_draft_drop(&worker).await;
}

async fn set_ticket_trashed(worker: &Deletions, trashed: bool) {
    let sql = "UPDATE checklist.tickets SET trashed=$3 WHERE project_id=$1 AND id=$2";
    sqlx::query(sql)
        .bind(PROJECT)
        .bind("files")
        .bind(trashed)
        .execute(worker.pool())
        .await
        .unwrap();
}

async fn set_ref_ticket(worker: &Deletions, target: &Value, object: Uuid, ticket: Option<&str>) {
    let sql = "UPDATE checklist.object_references SET ticket_id=$4
        WHERE project_id=$1 AND ref_kind='media_item_target' AND ref_id=$2 AND object_id=$3";
    sqlx::query(sql)
        .bind(PROJECT)
        .bind(target.as_str())
        .bind(object)
        .bind(ticket)
        .execute(worker.pool())
        .await
        .unwrap();
}

/// Publishing a successor refuses when a borrowed file's ticket is trashed or its reference
/// ticket_id disagrees with objects.ticket_id, and succeeds once live and matching.
#[checklist_test_pg::pg_test]
async fn publishing_refuses_borrowed_file_on_trashed_or_mismatched_ticket() {
    let worker = worker().await;
    seed_pictures(&worker).await;
    let (first, first_item, files) = pictures(&worker, Some("files")).await;
    decide(&worker.h, &first, &first_item).await;
    finish(&worker.h, &first, &first_item).await;
    let (second, copy) = succeed(&worker, (&first, &first_item), None).await;
    let draft_target = read(&worker.h, &second, &copy).await["draft_target_id"].clone();

    set_ticket_trashed(&worker, true).await;
    let trashed = try_publish(&worker, &second).await;
    set_ticket_trashed(&worker, false).await;
    assert_eq!(trashed, Err("MANAGED_ORIGINAL_UNAVAILABLE".into()));

    set_ref_ticket(&worker, &draft_target, files[0], None).await;
    let mismatched = try_publish(&worker, &second).await;
    set_ref_ticket(&worker, &draft_target, files[0], Some("files")).await;
    assert_eq!(mismatched, Err("MANAGED_ORIGINAL_UNAVAILABLE".into()));

    assert_eq!(try_publish(&worker, &second).await, Ok(()));
    shows(&worker, &second, &copy, &files).await;
}
