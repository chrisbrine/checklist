use crate::transfer_edge::{
    DEADLINE,
    qualification::{Fixture, cases::stall},
};

/// A stalled upload holds its admission, and so blocks its commit with
/// OBJECT_TRANSFER_IN_FLIGHT, only until a deadline bounded by its size.
/// An aborted client ends the admission at once.
pub(super) async fn verify(fx: &Fixture) -> f64 {
    let issuer = fx.issuer().await;
    let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
    let gateway = fx.edge(fx.garage, DEADLINE).await;
    let client = stall(fx, &gateway, &upload.grant).await;
    fx.wait_admissions(1).await;
    let lifetime: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM deadline - started_at)::float8
         FROM checklist.transfer_admissions WHERE finished_at IS NULL",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    // 60 s plus one second per 64 KiB (CL-625), far below the 15-minute cap.
    assert!((75.9..=76.1).contains(&lifetime), "{lifetime}");
    drop(client);
    fx.wait_admissions(0).await;
    lifetime
}
