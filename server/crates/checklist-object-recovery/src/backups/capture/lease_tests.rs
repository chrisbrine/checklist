use super::{
    CAPTURE_TIMEOUT, CaptureLease, Error, MAX_CAPTURE_OBJECTS, PresealCursor,
    callsite_schema::ReleaseProbe, lease::materialization_timeout, release_capture, release_effect,
};
use crate::cleanup::exclusive_effect;
use checklist_object_delta::incremental::acquire_effect_within;
use sqlx::{
    PgConnection, PgPool,
    postgres::{PgAdvisoryLock, PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Notify},
    time::Instant,
};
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
/// only a cloned lease drops later on the test thread with zero activity on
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

async fn open_probed_test_pools() -> Option<(PgPool, PgPool, ReleaseProbe)> {
    let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
        return None;
    };
    let opts = PgConnectOptions::from_str(&dsn).unwrap();
    let pool_b = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let probe = ReleaseProbe::new(pool_b.clone());
    let pool_a = probe.connect_probed(opts, 2).await;
    Some((pool_a, pool_b, probe))
}

/// Regression for CL-800 item 2 (kills mutant M6): when `acquire_effect_within`
/// hits its deadline while acquisition is still in flight, the spawned task
/// explicitly runs `guard.release_now().await` before the connection returns to
/// the pool (failing if only sqlx's queued Drop unlock runs).
#[tokio::test(flavor = "current_thread")]
async fn acquire_effect_within_releases_in_flight_lock_after_deadline() {
    let Some((pool_a, pool_b, probe)) = open_probed_test_pools().await else {
        return;
    };
    let operation = Uuid::new_v4();
    let proceed = Arc::new(Notify::new());
    let (p_a, gate) = (pool_a.clone(), proceed.clone());

    let res = acquire_effect_within(
        async move {
            gate.notified().await;
            exclusive_effect(&p_a, operation).await
        },
        Instant::now() + Duration::from_millis(15),
        Error::Unproved,
    )
    .await;
    assert!(matches!(res, Err(Error::Unproved)));

    probe.arm(operation);
    proceed.notify_one();
    assert!(
        probe.wait_returned().await,
        "in-flight acquire after deadline must call release_now() before pool return"
    );
    let mut conn_b = pool_b.acquire().await.unwrap();
    assert!(try_lock_direct(&mut conn_b, operation).await);
    drop(conn_b);
    pool_a.close().await;
    pool_b.close().await;
}

async fn delayed_acquire(
    pool_a: PgPool,
    op: Uuid,
    delay: Duration,
) -> super::Res<sqlx::postgres::PgAdvisoryLockGuard<sqlx::pool::PoolConnection<sqlx::Postgres>>> {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    exclusive_effect(&pool_a, op).await
}

async fn run_race_round(
    pool_a: &PgPool,
    conn_b: &mut PgConnection,
    probe: &ReleaseProbe,
    round: u64,
) {
    let op = Uuid::new_v4();
    let delay = Duration::from_micros((round % 5) * 300);
    probe.arm(op);
    let res = acquire_effect_within(
        delayed_acquire(pool_a.clone(), op, delay),
        Instant::now() + Duration::from_micros(400),
        Error::Unproved,
    )
    .await;
    match res {
        Ok(guard) => {
            probe.disarm();
            release_effect(guard).await;
        }
        Err(Error::Unproved) => {
            assert!(
                probe.wait_returned().await,
                "round {round} timed-out acquire must unlock before pool return"
            );
        }
        Err(other) => panic!("round {round} unexpected acquire error: {other:?}"),
    }
    assert!(
        try_lock_direct(conn_b, op).await,
        "round {round} lock must be free after acquire_effect_within"
    );
}

/// Regression for CL-800 item 2: under concurrent multi-thread deadline/acquire
/// races, `acquire_effect_within` always leaves the advisory lock explicitly
/// unlocked before any timed-out connection returns to the pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_effect_within_closes_deadline_race_under_concurrent_send() {
    let Some((pool_a, pool_b, probe)) = open_probed_test_pools().await else {
        return;
    };
    let mut conn_b = pool_b.acquire().await.unwrap();
    for round in 0..25u64 {
        run_race_round(&pool_a, &mut conn_b, &probe, round).await;
    }
    drop(conn_b);
    pool_a.close().await;
    pool_b.close().await;
}
