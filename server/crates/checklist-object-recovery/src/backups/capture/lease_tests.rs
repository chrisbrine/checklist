use super::{
    CAPTURE_TIMEOUT, CaptureLease, Error, MAX_CAPTURE_OBJECTS, PresealCursor,
    materialization_timeout, release_capture, release_effect,
};
use crate::cleanup::exclusive_effect;
use sqlx::postgres::PgPoolOptions;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use uuid::Uuid;

#[test]
fn materialization_budget_preserves_base_and_scales_with_captured_count() {
    assert_eq!(materialization_timeout(0).unwrap(), CAPTURE_TIMEOUT);
    assert_eq!(
        materialization_timeout(245_839).unwrap(),
        Duration::from_millis(26_383_900)
    );
    assert_eq!(
        materialization_timeout(MAX_CAPTURE_OBJECTS).unwrap(),
        Duration::from_secs(51_800)
    );
}

#[test]
fn materialization_budget_refuses_invalid_counts() {
    assert!(materialization_timeout(-1).is_err());
    assert!(materialization_timeout(MAX_CAPTURE_OBJECTS + 1).is_err());
    assert!(materialization_timeout(i64::MAX).is_err());
}

/// Regression for CL-774 item 5: an immediate retry or abort right after a
/// capture lease / exclusive effect release must never hit `Error::Busy`
/// while a second pooled connection races a queued `Drop`-time unlock.
#[tokio::test(flavor = "current_thread")]
async fn immediate_reacquire_after_release_never_sees_busy() {
    let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
        eprintln!("capture lease test skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let pool_a = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect(&dsn)
        .await
        .unwrap();
    let pool_b = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect(&dsn)
        .await
        .unwrap();
    let materializing = Arc::new(Mutex::new(PresealCursor::default()));
    let operation = Uuid::new_v4();

    for round in 0..20 {
        let _local = materializing.clone().lock_owned().await;
        let db = Mutex::new(
            exclusive_effect(&pool_a, operation)
                .await
                .unwrap_or_else(|e| panic!("round {round} capture acquire failed: {e:?}")),
        );
        let effect = Arc::new(CaptureLease { db, _local });
        assert!(
            matches!(exclusive_effect(&pool_b, operation).await, Err(Error::Busy)),
            "round {round} must reject concurrent effect while lease is held"
        );
        release_capture(effect).await;

        let retry = exclusive_effect(&pool_b, operation)
            .await
            .unwrap_or_else(|e| panic!("round {round} immediate retry hit {e:?}"));
        release_effect(retry).await;
    }
    pool_a.close().await;
    pool_b.close().await;
}
