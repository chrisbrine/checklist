use super::*;
use std::future::ready;

#[tokio::test]
async fn transfer_grant_waits_for_retention_and_returns_the_first_acquisition() {
    let mut waits = 0;
    let granted = wait_for_fence(|| {
        waits += 1;
        ready(Ok((waits == 3).then_some(42)))
    })
    .await
    .unwrap();
    assert_eq!((waits, granted), (3, 42));
}

#[tokio::test]
async fn transfer_grant_bounds_contention_and_stops_on_other_failures() {
    let mut waits = 0;
    let busy = wait_for_fence(|| {
        waits += 1;
        ready(Ok(None::<()>))
    })
    .await
    .unwrap_err();
    assert_eq!(
        (waits, busy.code.as_str()),
        (MAX_FENCE_WAITS, "OBJECT_WORK_BUSY")
    );
    let refused = wait_for_fence::<(), _>(|| {
        waits += 1;
        ready(Err(Failure::invalid()))
    })
    .await
    .unwrap_err();
    assert_eq!(
        (waits, refused.code.as_str()),
        (MAX_FENCE_WAITS + 1, "INVALID_INPUT")
    );
}
