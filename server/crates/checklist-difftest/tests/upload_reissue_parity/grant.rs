use super::{Duration, Harness, PROJECT, StatusCode, succeed};

#[checklist_test_pg::pg_test]
async fn upload_reissue_waits_for_retention_without_replacing_the_reservation() {
    let h = Harness::start().await;
    let original = h.reserve_owner().await;
    let mut retention = h.fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
        .fetch_one(&mut *retention)
        .await
        .unwrap();
    let request = h.reissue(
        PROJECT,
        original.upload(),
        &original.selector,
        &h.fixture.owner,
    );
    let release = async {
        tokio::time::sleep(Duration::from_millis(2300)).await;
        retention.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(request, release);
    let replacement = succeed(result);
    assert_eq!(replacement["data"]["upload_id"], original.data["upload_id"]);
    assert_eq!(replacement["data"]["sha256"], original.data["sha256"]);
    assert_eq!(h.reservations().await, 1);
    assert_eq!(h.grants(original.upload()).await, 2);
}

#[checklist_test_pg::pg_test]
async fn upload_reissue_refuses_exact_expired_reservation() {
    let h = Harness::start().await;
    let reservation = h.reserve_owner().await;
    h.expire_original_deadline(&reservation).await;
    h.refused_without_new_grant(&reservation, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
}
