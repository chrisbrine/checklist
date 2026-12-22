use super::{Browser, Fixture, Method, PROJECT, StatusCode, assert_status, net, wire};
use serde_json::{Value, json};

pub(super) async fn check(f: &Fixture, browser: &Browser<'_>, source: &Value) {
    for ready in [true, false] {
        let target = if ready {
            "retained-ready"
        } else {
            "retained-incomplete"
        };
        select_retained_target(f, target, ready).await;
        let mut exact = source.to_owned();
        exact["target_id"] = json!(target);
        let inbox = net::body(browser.request(
            Method::GET,
            "/v1/workspace?surface=requests&owner_inbox_kind=media",
        ))
        .await;
        assert_eq!(
            inbox["data"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == source["item_id"]),
            ready,
        );
        let status = if ready {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_status(browser.post(wire::RESOLVE, &exact), status).await;
    }
}

async fn select_retained_target(f: &Fixture, target: &str, ready: bool) {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records (id,project_id,revision,family,round_id,item_id,details)
         SELECT $2,project_id,1,family,round_id,item_id,
           (details::jsonb - 'publication_ready') || jsonb_build_object('metadata',$3::jsonb)
         FROM checklist.media_records WHERE project_id=$1 AND id='target-m3'",
    )
    .bind(PROJECT)
    .bind(target)
    .bind(if ready { json!({"label":"Ready"}) } else { json!({}) })
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
            (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         SELECT object_id,ref_kind,$2,representation,project_id,ticket_id,active
         FROM checklist.object_references WHERE project_id=$1 AND ref_id='target-m3'",
    )
    .bind(PROJECT)
    .bind(target)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.media_records SET revision=revision+1,
            details=details::jsonb || jsonb_build_object('draft_target_id',$2::text)
         WHERE project_id=$1 AND id='item-m3'",
    )
    .bind(PROJECT)
    .bind(target)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}
