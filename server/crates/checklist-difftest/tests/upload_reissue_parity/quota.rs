#[path = "quota_lock_order.rs"]
mod quota_lock_order;

use super::{Audience, Digest, Harness, PROJECT, StatusCode, Uuid, Value, json, refused, send};

pub(super) const GIB: u64 = 1 << 30;

#[checklist_test_pg::pg_test]
async fn aged_capture_reservations_release_project_quota_for_changed_bytes() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let mut stale = Vec::new();
    for size in [
        732_000_000,
        732_100_000,
        732_200_000,
        732_500_000,
        758_000_000,
    ] {
        let upload = h.reserve_owner_with(&capture(size)).await.upload();
        h.note_admitted_put(upload).await;
        h.note_ended_put(upload).await;
        stale.push(upload);
    }
    age(&h, &stale, 120).await;

    let mut input = capture(758_000_000);
    input["sha256"] = json!(Digest::hash(b"different capture"));
    let fresh = h.reserve_owner_with(&input).await;
    assert_eq!(states(&h, &stale).await, vec![expired(); 5]);
    assert_eq!(states(&h, &[fresh.upload()]).await, vec![reserved()]);
    assert_eq!(h.reservations().await, 6);
}

#[checklist_test_pg::pg_test]
async fn quota_reclaim_waits_an_hour_after_each_put_ends() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let recent = h.reserve_owner_with(&capture(GIB)).await.upload();
    let old = h.reserve_owner_with(&capture(GIB)).await.upload();
    for upload in [recent, old] {
        h.note_admitted_put(upload).await;
        h.note_ended_put(upload).await;
    }
    age(&h, &[recent], 10).await;
    age(&h, &[old], 120).await;

    h.reserve_owner_with(&capture(GIB)).await;
    assert_eq!(states(&h, &[recent]).await, vec![reserved()]);
    assert_eq!(states(&h, &[old]).await, vec![expired()]);
}

#[checklist_test_pg::pg_test]
async fn refused_owner_reservation_cannot_reclaim_quota() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let stale = h.reserve_owner_with(&capture(GIB)).await.upload();
    age(&h, &[stale], 120).await;
    let args = capture(GIB);
    let admission = h
        .fixture
        .service
        .mint(&h.fixture.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let request = h
        .request("uploads", PROJECT, &h.fixture.owner)
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", admission.proof());
    let reply = send(request, &args).await;
    assert_eq!(reply.1["error"]["code"], "OWNER_PROOF_REFUSED");
    refused(reply, StatusCode::FORBIDDEN);
    assert_eq!(states(&h, &[stale]).await, vec![reserved()]);
    assert_eq!(h.reservations().await, 1);
}

#[checklist_test_pg::pg_test]
async fn active_capture_stays_charged_after_its_grant_expires() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    for _ in 0..3 {
        h.reserve_owner_with(&capture(GIB)).await;
    }
    let active = h.reserve_owner_with(&capture(GIB / 2)).await.upload();
    let never_admitted = h.reserve_owner_with(&capture(GIB / 2)).await.upload();
    h.note_admitted_put(active).await;
    age(&h, &[active, never_admitted], 10).await;

    let (_, reply) = h.owner_reservation(&capture(GIB)).await;
    assert_eq!(reply.1["command_outcome"], "rejected");
    assert_eq!(reply.1["error"]["code"], "UPLOAD_QUOTA_EXCEEDED");
    assert_eq!(
        reply.1["error"]["details"],
        json!({
            "pending_uploads":4, "pending_bytes":3 * GIB + GIB / 2,
            "limit_bytes":4 * GIB, "requested_bytes":GIB
        })
    );
    refused(reply, StatusCode::CONFLICT);
    assert_eq!(states(&h, &[active]).await, vec![reserved()]);
    assert_eq!(states(&h, &[never_admitted]).await, vec![expired()]);
}

#[checklist_test_pg::pg_test]
async fn quota_reclaim_skips_the_commit_fence_and_the_claimed_copy() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (mut input, staged) = h.fill_capture_quota().await;
    let upload = staged.upload();
    h.note_admitted_put(upload).await;
    h.note_ended_put(upload).await;
    age(&h, &[upload], 120).await;
    input["sha256"] = json!(Digest::hash(b"different capture"));

    let mut commit = h.fixture.pool.begin().await.unwrap();
    let object: Uuid = sqlx::query_scalar(
        "SELECT o.id FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE u.id=$1 FOR UPDATE OF o",
    )
    .bind(upload)
    .fetch_one(&mut *commit)
    .await
    .unwrap();
    h.assert_capture_at_quota(&input).await;
    mark_commit_copying(&mut commit, upload, object).await;
    commit.commit().await.unwrap();

    h.assert_capture_at_quota(&input).await;
    assert_eq!(
        states(&h, &[upload]).await,
        vec![("copying".into(), "verifying".into())]
    );
}

pub(super) async fn mark_commit_copying(
    commit: &mut sqlx::PgConnection,
    upload: Uuid,
    object: Uuid,
) {
    sqlx::query("UPDATE checklist.objects SET state='verifying' WHERE id=$1")
        .bind(object)
        .execute(&mut *commit)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.uploads SET state='copying',commit_command_id=$2 WHERE id=$1")
        .bind(upload)
        .bind(Uuid::new_v4())
        .execute(&mut *commit)
        .await
        .unwrap();
}

pub(super) fn capture(size: u64) -> Value {
    json!({"kind":"source_capture","name":"source.archive","task_id":"upload-ticket",
           "size":size,"sha256":Digest::hash(b"capture")})
}

fn expired() -> (String, String) {
    ("expired".into(), "expired".into())
}

fn reserved() -> (String, String) {
    ("reserved".into(), "reserved".into())
}

pub(super) async fn states(h: &Harness, uploads: &[Uuid]) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT u.state,o.state FROM checklist.uploads u
         JOIN checklist.objects o ON o.id=u.object_id WHERE u.id=ANY($1)",
    )
    .bind(uploads)
    .fetch_all(&h.fixture.pool)
    .await
    .unwrap()
}

pub(super) async fn age(h: &Harness, uploads: &[Uuid], ended_minutes_ago: i32) {
    let mut db = h.fixture.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE checklist.objects o SET created_at=now()-make_interval(mins => $2 + 6)
                 FROM checklist.uploads u WHERE u.object_id=o.id AND u.id=ANY($1)",
    )
    .bind(uploads)
    .bind(ended_minutes_ago)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.transfer_grants SET created_at=now()-make_interval(mins => $2 + 6),
                 expires_at=now()-make_interval(mins => $2 + 1) WHERE upload_id=ANY($1)",
    )
    .bind(uploads)
    .bind(ended_minutes_ago)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.transfer_admissions a
                 SET started_at=now()-make_interval(mins => $2 + 2),
                     deadline=CASE WHEN a.finished_at IS NULL THEN a.deadline ELSE now()-make_interval(mins => $2 - 1) END,
                     edge_ended_at=CASE WHEN a.edge_ended_at IS NOT NULL THEN now()-make_interval(mins => $2) END,
                     proxy_ended_at=CASE WHEN a.proxy_ended_at IS NOT NULL THEN now()-make_interval(mins => $2) END,
                     finished_at=CASE WHEN a.finished_at IS NOT NULL THEN now()-make_interval(mins => $2) END
                 FROM checklist.transfer_grants g WHERE a.grant_id=g.id AND g.upload_id=ANY($1)",
    )
    .bind(uploads)
    .bind(ended_minutes_ago)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
}
