use super::{
    CAPTURE_TIMEOUT, CaptureLease, Error, MAX_CAPTURE_OBJECTS, PresealCursor,
    lease::materialization_timeout, release_capture, release_effect,
};
use crate::cleanup::exclusive_effect;
use sqlx::{
    PgConnection, PgPool,
    postgres::{PgAdvisoryLock, PgPoolOptions},
};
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

async fn open_test_pools() -> Option<(PgPool, PgPool)> {
    let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
        eprintln!("capture lease test skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return None;
    };
    let pool_a = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect(&dsn)
        .await
        .unwrap();
    let pool_b = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect(&dsn)
        .await
        .unwrap();
    Some((pool_a, pool_b))
}

async fn try_lock_direct(conn: &mut PgConnection, id: Uuid) -> bool {
    let lock = PgAdvisoryLock::new(format!("checklist.retention.effect:{id}"));
    match lock.try_acquire(conn).await.unwrap() {
        sqlx::Either::Left(guard) => {
            guard.release_now().await.unwrap();
            true
        }
        sqlx::Either::Right(_) => false,
    }
}

/// Regression for CL-774 item 5: an immediate retry or abort right after a
/// capture lease / exclusive effect release must never hit `Error::Busy`
/// while a second pooled connection races a queued `Drop`-time unlock.
#[tokio::test(flavor = "current_thread")]
async fn immediate_reacquire_after_release_never_sees_busy() {
    let Some((pool_a, pool_b)) = open_test_pools().await else {
        return;
    };
    let materializing = Arc::new(Mutex::new(PresealCursor::default()));
    let operation = Uuid::new_v4();

    for round in 0..20 {
        let local = materializing.clone().lock_owned().await;
        let guard = exclusive_effect(&pool_a, operation)
            .await
            .unwrap_or_else(|e| panic!("round {round} capture acquire failed: {e:?}"));
        let effect = CaptureLease::new(guard, local);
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

struct LeaseHarness {
    pool_a: PgPool,
    pool_b: PgPool,
    conn_b: sqlx::pool::PoolConnection<sqlx::Postgres>,
    materializing: Arc<Mutex<PresealCursor>>,
    operation: Uuid,
}

impl LeaseHarness {
    async fn open() -> Option<Self> {
        let (pool_a, pool_b) = open_test_pools().await?;
        let conn_b = pool_b.acquire().await.unwrap();
        Some(Self {
            pool_a,
            pool_b,
            conn_b,
            materializing: Arc::new(Mutex::new(PresealCursor::default())),
            operation: Uuid::new_v4(),
        })
    }

    async fn acquire(&self) -> super::CaptureEffect {
        let local = self.materializing.clone().lock_owned().await;
        let guard = exclusive_effect(&self.pool_a, self.operation)
            .await
            .unwrap();
        CaptureLease::new(guard, local)
    }

    async fn assert_unlocked_and_close(mut self, message: &str) {
        assert!(self.materializing.try_lock().is_ok());
        assert!(
            try_lock_direct(&mut self.conn_b, self.operation).await,
            "{message}"
        );
        let retry = exclusive_effect(&self.pool_b, self.operation)
            .await
            .unwrap();
        release_effect(retry).await;
        drop(self.conn_b);
        self.pool_a.close().await;
        self.pool_b.close().await;
    }
}

/// Regression for CL-789 A4: when a background task holds an `Arc` clone of the
/// capture lease past `release_capture`, the lock stays held until that clone
/// drops and then unlocks explicitly rather than falling back to delayed Drop.
#[tokio::test(flavor = "current_thread")]
async fn outliving_lease_clone_releases_explicitly_when_dropped() {
    let Some(mut fx) = LeaseHarness::open().await else {
        return;
    };
    let effect = fx.acquire().await;
    let clone = effect.clone();
    let (drop_tx, drop_rx) = std::sync::mpsc::channel::<()>();
    let holder = tokio::task::spawn_blocking(move || {
        let _ = drop_rx.recv();
        drop(clone);
    });

    let releasing = tokio::spawn(release_capture(effect));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !try_lock_direct(&mut fx.conn_b, fx.operation).await,
        "lock must stay held while outliving lease clone is alive"
    );
    assert!(
        fx.materializing.try_lock().is_err(),
        "local preseal mutex must stay held while outliving lease clone is alive"
    );

    drop_tx.send(()).unwrap();
    holder.await.unwrap();
    releasing.await.unwrap();
    fx.assert_unlocked_and_close("lock must be explicitly unlocked once outliving clone drops")
        .await;
}

/// Regression for CL-789 A4: even if the capture is cancelled externally and
/// only a cloned lease drops later on a blocking thread with zero activity on
/// `pool_a`, `CaptureLease::drop` still drives explicit `release_now`.
#[tokio::test(flavor = "current_thread")]
async fn dropped_lease_clone_without_release_capture_still_unlocks_explicitly() {
    let Some(mut fx) = LeaseHarness::open().await else {
        return;
    };
    let effect = fx.acquire().await;
    let clone = effect.clone();
    drop(effect);
    assert!(!try_lock_direct(&mut fx.conn_b, fx.operation).await);

    drop(clone);
    let local = tokio::time::timeout(Duration::from_secs(2), fx.materializing.lock())
        .await
        .expect("outliving clone drop must complete explicit unlock and release local guard");
    drop(local);
    fx.assert_unlocked_and_close("direct probe must see lock unlocked without touching pool_a")
        .await;
}
